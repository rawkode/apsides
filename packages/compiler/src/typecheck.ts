import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

/** No host paths cross this interface. Only the compiler assembles check groups. */
export interface CheckRequest {
  sources: [string, string][];
  sdk: [string, string][];
  imports: [string, string][];
  groups: {
    roots: string[];
    generated?: [string, string][];
    context?: string;
  }[];
}

// Follow only TypeScript's own ES library references. A triple-slash directive
// in an author module cannot opt into DOM types, @types/bun or another file.
const library = () => {
  const directory = dirname(fileURLToPath(import.meta.resolve("typescript")));
  const files = new Map<string, string>();
  function load(name: string) {
    const file = `lib.${name}.d.ts`;
    if (files.has(`/lib/${file}`)) return;
    const text = readFileSync(join(directory, file), "utf8");
    files.set(`/lib/${file}`, text);
    for (const match of text.matchAll(/\/\/\/\s*<reference lib="([a-z0-9.]+)"/gi)) load(match[1]!.toLowerCase());
  }
  load("esnext");
  return files;
};

export function typecheck(request: CheckRequest): void {
  const inputs = library();
  for (const [name, value] of request.sources) inputs.set(`/source/${name}`, value);
  for (const [name, value] of request.sdk) inputs.set(`/sdk/${name}`, value);
  const options: ts.CompilerOptions = {
    target: ts.ScriptTarget.ESNext,
    module: ts.ModuleKind.Preserve,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    jsx: ts.JsxEmit.ReactJSXDev,
    jsxImportSource: "@apsides/kubernetes",
    strict: true,
    skipDefaultLibCheck: true,
    allowJs: true,
    checkJs: true,
    allowImportingTsExtensions: true,
    resolveJsonModule: true,
    noUncheckedSideEffectImports: true,
    noEmit: true,
    verbatimModuleSyntax: true,
    types: [],
    lib: ["lib.esnext.d.ts"],
    paths: Object.fromEntries(request.imports.map(([specifier, logical]) => [specifier, [`/sdk/${logical}`]])),
  };
  for (const group of request.groups) {
    const files = new Map(inputs);
    for (const [name, value] of group.generated ?? []) files.set(name, value);
    // Deliberately implement a closed filesystem. Falling back to ts.sys here
    // would allow a reference path or a type-only import to read the host.
    const host: ts.CompilerHost = {
      getSourceFile(name, languageVersion) {
        const text = files.get(name);
        return text === undefined ? undefined : ts.createSourceFile(name, text, languageVersion);
      },
      getDefaultLibFileName: () => "/lib/lib.esnext.d.ts",
      writeFile() { throw new Error("typecheck cannot emit files"); },
      getCurrentDirectory: () => "/",
      getCanonicalFileName: name => name,
      useCaseSensitiveFileNames: () => true,
      getNewLine: () => "\n",
      fileExists: name => files.has(name),
      readFile: name => files.get(name),
    };
    const program = ts.createProgram(group.roots, options, host);
    const errors = ts.getPreEmitDiagnostics(program).filter(d => d.category === ts.DiagnosticCategory.Error);
    if (errors.length) {
      const message = errors.slice(0, 20).map(d => {
        const reason = ts.flattenDiagnosticMessageText(d.messageText, "\n");
        const pos = d.file && d.start !== undefined ? d.file.getLineAndCharacterOfPosition(d.start) : undefined;
        const location = pos ? `\n  at ${d.file!.fileName}:${pos.line + 1}:${pos.character + 1}` : "";
        return `TS${d.code} [ERROR]: ${reason}${location}`;
      }).join("\n");
      throw new Error(`${group.context ?? "source type check failed"}: ${message}`);
    }
  }
}

if (import.meta.main) {
  try {
    typecheck(JSON.parse(await Bun.stdin.text()));
  } catch (error) {
    console.error((error as Error).message);
    process.exitCode = 1;
  }
}
