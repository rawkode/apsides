import { posix } from "node:path";
import ts from "typescript";
import type { ApsidesIR, DeploymentDefinition, MiddlewareConfigValue, MiddlewareDeclaration, MiddlewareDraft, MiddlewareSourceReference, ResourceDeclaration } from "../../kubernetes/src/model.ts";

export type MiddlewareReference = MiddlewareSourceReference;

export interface MiddlewareExtraction {
  /** Runtime imports are replaced by inert descriptors, never evaluated while authoring. */
  readonly sources: ReadonlyMap<string, string>;
  readonly references: readonly MiddlewareReference[];
}

interface ImportBinding { readonly module: string; readonly exported: string; readonly statement: ts.ImportDeclaration }
interface Edit { readonly start: number; readonly end: number; readonly text: string }
const sdk = "@apsides/kubernetes";
const bindingNames = (name: ts.BindingName): string[] => ts.isIdentifier(name) ? [name.text] : name.elements.flatMap(element => ts.isOmittedExpression(element) ? [] : bindingNames(element.name));
function rejectShadowedImport(source: ts.SourceFile, name: string): void {
  const visit = (node: ts.Node): void => {
    if (((ts.isParameter(node) || ts.isVariableDeclaration(node)) && bindingNames(node.name).includes(name)) || ((ts.isFunctionDeclaration(node) || ts.isClassDeclaration(node)) && node.name?.text === name)) throw new Error(`middleware import binding ${name} cannot be shadowed`);
    ts.forEachChild(node, visit);
  };
  visit(source);
}
const nameOf = (node: ts.PropertyName): string | undefined => ts.isIdentifier(node) || ts.isStringLiteral(node) ? node.text : undefined;
const property = (node: ts.ObjectLiteralExpression, name: string): ts.PropertyAssignment | undefined => {
  const matching = node.properties.filter(item => ts.isPropertyAssignment(item) && nameOf(item.name) === name);
  if (matching.length !== 1) throw new Error(`middleware requires exactly one ${name} property`);
  return matching[0] as ts.PropertyAssignment;
};

/**
 * Resolve imported middleware before bundling. Deliberately accepts a small,
 * inspectable effect declaration vocabulary instead of guessing whole-program
 * data flow: direct context calls, literal variant keys and immutable config
 * aliases. Runtime control flow and ordinary computation remain TypeScript.
 */
export function extractMiddlewareReferences(sources: ReadonlyMap<string, string>): MiddlewareExtraction {
  const parsed = new Map([...sources].map(([path, text]) => [path, ts.createSourceFile(path, text, ts.ScriptTarget.Latest, true, path.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS)]));
  const references: MiddlewareReference[] = [];
  const lowered = new Map(sources);
  for (const [file, source] of parsed) {
    const imports = new Map<string, ImportBinding>();
    const deployments = new Set<string>();
    for (const node of source.statements) {
      if (!ts.isImportDeclaration(node) || !ts.isStringLiteral(node.moduleSpecifier) || node.importClause?.isTypeOnly) continue;
      const module = node.moduleSpecifier.text;
      const clause = node.importClause;
      if (!clause) continue;
      if (clause.name) imports.set(clause.name.text, { module, exported: "default", statement: node });
      if (clause.namedBindings && ts.isNamedImports(clause.namedBindings)) {
        for (const binding of clause.namedBindings.elements) {
          if (binding.isTypeOnly) continue;
          const exported = binding.propertyName?.text ?? binding.name.text;
          imports.set(binding.name.text, { module, exported, statement: node });
          if (module === sdk && exported === "Deployment") deployments.add(binding.name.text);
        }
      }
    }
    const replaced = new Map<ts.ImportDeclaration, Map<string, MiddlewareReference[]>>();
    const visit = (node: ts.Node): void => {
      if ((ts.isJsxSelfClosingElement(node) || ts.isJsxOpeningElement(node)) && ts.isIdentifier(node.tagName) && deployments.has(node.tagName.text)) {
        const attribute = node.attributes.properties.find(item => ts.isJsxAttribute(item) && item.name.getText(source) === "middleware");
        if (attribute && ts.isJsxAttribute(attribute)) {
          const expression = attribute.initializer && ts.isJsxExpression(attribute.initializer) ? attribute.initializer.expression : undefined;
          if (!expression || !ts.isObjectLiteralExpression(expression) || expression.properties.some(ts.isSpreadAssignment)) throw new Error("middleware must be a literal { handler, config } declaration without spreads");
          const handler = property(expression, "handler")!.initializer;
          property(expression, "config");
          if (!ts.isIdentifier(handler)) throw new Error("middleware.handler must be a directly imported default or named function; inline functions and captured authoring closures are unsupported");
          const binding = imports.get(handler.text);
          if (!binding || !binding.module.startsWith(".")) throw new Error("middleware.handler must be a directly imported locked local module export");
          rejectShadowedImport(source, handler.text);
          rejectShadowedImport(source, node.tagName.text);
          const module = resolveLocked(file, binding.module, sources);
          const runtime = parsed.get(module)!;
          const fn = exportedFunction(runtime, binding.exported);
          const effects = collectEffects(fn, runtime);
          validateRuntimeClosure(module, parsed);
          const location = source.getLineAndCharacterOfPosition(attribute.getStart(source));
          const site = source.getLineAndCharacterOfPosition(node.getStart(source));
          const reference: MiddlewareReference = { source: { file, line: location.line + 1, column: location.character + 1 }, site: { file, line: site.line + 1, column: site.character + 1 }, module, export: binding.exported, ...effects };
          references.push(reference);
          const names = replaced.get(binding.statement) ?? new Map();
          names.set(handler.text, [...names.get(handler.text) ?? [], reference]);
          replaced.set(binding.statement, names);
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
    const edits: Edit[] = [];
    for (const [statement, bindings] of replaced) {
      const imported = [...imports].filter(([, binding]) => binding.statement === statement);
      if (imported.some(([name]) => !bindings.has(name))) throw new Error("middleware runtime imports cannot also supply authoring values; split the authoring and runtime modules");
      const lineEnd = source.text.indexOf("\n", statement.end);
      const tail = source.text.slice(statement.end, lineEnd < 0 ? source.text.length : lineEnd);
      const scanner = ts.createScanner(ts.ScriptTarget.Latest, true, ts.LanguageVariant.Standard, tail);
      if (scanner.scan() !== ts.SyntaxKind.EndOfFileToken) throw new Error("middleware runtime imports must end their source line; move following code to a new line to preserve source locations");
      const text = [...bindings].map(([name, references]) => `const ${name} = Object.freeze({ $middleware: ${JSON.stringify(references)} });`).join(" ");
      edits.push({ start: statement.getStart(source), end: statement.end, text });
    }
    let text = source.text;
    for (const edit of edits.sort((a, b) => b.start - a.start)) {
      const lineCount = (text.slice(edit.start, edit.end).match(/\n/g) ?? []).length;
      text = text.slice(0, edit.start) + edit.text + "\n".repeat(lineCount) + text.slice(edit.end);
    }
    lowered.set(file, text);
  }
  return { sources: lowered, references };
}

function resolveLocked(importer: string, specifier: string, sources: ReadonlyMap<string, unknown>): string {
  const path = posix.normalize(posix.join(posix.dirname(importer), specifier));
  if (path.startsWith("../") || path.startsWith("/") || !sources.has(path)) throw new Error(`middleware import is absent from the source lock: ${specifier}`);
  return path;
}

function exportedFunction(source: ts.SourceFile, exported: string): ts.FunctionLikeDeclaration {
  let local: string | undefined;
  let direct: ts.FunctionLikeDeclaration | undefined;
  for (const statement of source.statements) {
    if (ts.isExportAssignment(statement) && !statement.isExportEquals && exported === "default") {
      if (ts.isIdentifier(statement.expression)) local = statement.expression.text;
      else if (ts.isArrowFunction(statement.expression) || ts.isFunctionExpression(statement.expression)) direct = statement.expression;
    }
    const modifiers = ts.canHaveModifiers(statement) ? ts.getModifiers(statement) : undefined;
    const isExported = modifiers?.some(modifier => modifier.kind === ts.SyntaxKind.ExportKeyword);
    const isDefault = modifiers?.some(modifier => modifier.kind === ts.SyntaxKind.DefaultKeyword);
    if (ts.isFunctionDeclaration(statement) && statement.body && ((exported === "default" && isDefault) || (isExported && !isDefault && statement.name?.text === exported))) direct = statement;
    if (isExported && ts.isVariableStatement(statement) && statement.declarationList.declarations.some(item => ts.isIdentifier(item.name) && item.name.text === exported)) local = exported;
    if (ts.isExportDeclaration(statement) && !statement.moduleSpecifier && statement.exportClause && ts.isNamedExports(statement.exportClause)) {
      const binding = statement.exportClause.elements.find(item => item.name.text === exported);
      if (binding) local = binding.propertyName?.text ?? binding.name.text;
    }
  }
  if (!direct && local) {
    for (const statement of source.statements) {
      if (ts.isFunctionDeclaration(statement) && statement.name?.text === local && statement.body) direct = statement;
      if (ts.isVariableStatement(statement) && (statement.declarationList.flags & ts.NodeFlags.Const)) {
        for (const declaration of statement.declarationList.declarations) {
          if (ts.isIdentifier(declaration.name) && declaration.name.text === local && declaration.initializer && (ts.isArrowFunction(declaration.initializer) || ts.isFunctionExpression(declaration.initializer))) direct = declaration.initializer;
        }
      }
    }
  }
  if (!direct?.body) throw new Error(`middleware export ${exported} must directly define a function in ${source.fileName}; re-exported or computed handlers are unsupported`);
  return direct;
}

function collectEffects(fn: ts.FunctionLikeDeclaration, source: ts.SourceFile): Pick<MiddlewareReference, "variants" | "egress" | "services" | "serviceReads" | "applyFields"> {
  const parameter = fn.parameters[0];
  if (!parameter || !ts.isIdentifier(parameter.name)) throw new Error("middleware requires one named context parameter for static capability declarations");
  const context = parameter.name.text;
  const aliases = new Map<string, readonly string[]>();
  const handles = new Map<string, readonly string[]>();
  const variants: string[] = [];
  const egress: MiddlewareReference["egress"][number][] = [];
  const services: (readonly string[])[] = [];
  const serviceReads: (readonly string[])[] = [];
  const applyFields = new Set<"spec.replicas">();
  const configPath = (expression: ts.Expression): readonly string[] | undefined => {
    if (ts.isIdentifier(expression)) return aliases.get(expression.text);
    if (ts.isPropertyAccessExpression(expression)) {
      if (ts.isIdentifier(expression.expression) && expression.expression.text === context && expression.name.text === "config") return [];
      const base = configPath(expression.expression);
      return base && [...base, expression.name.text];
    }
    return undefined;
  };
  const contextMember = (expression: ts.Expression, member: string): boolean => ts.isPropertyAccessExpression(expression) && ts.isIdentifier(expression.expression) && expression.expression.text === context && expression.name.text === member;
  const resourcePath = (expression: ts.Expression): readonly string[] | undefined => {
    if (ts.isIdentifier(expression)) return handles.get(expression.text);
    if (ts.isCallExpression(expression) && contextMember(expression.expression, "resource") && expression.arguments.length === 1) return configPath(expression.arguments[0]!);
    return undefined;
  };
  const urlOrigin = (expression: ts.Expression): MiddlewareReference["egress"][number] | undefined => {
    const config = configPath(expression);
    if (config?.length) return { config };
    if (ts.isStringLiteral(expression) || ts.isNoSubstitutionTemplateLiteral(expression)) {
      try { const url = new URL(expression.text); if (url.protocol === "https:" && !url.username && !url.password) return { url: url.origin }; } catch { /* reported below */ }
    }
    if (ts.isTemplateExpression(expression)) {
      if (expression.head.text === "" && expression.templateSpans.length && expression.templateSpans[0]!.literal.text.startsWith("/")) return urlOrigin(expression.templateSpans[0]!.expression);
      // Dynamic text is allowed only after an already closed URL authority.
      if (/^https:\/\/[^/?#]+[/?#]/.test(expression.head.text)) {
        try { const url = new URL(expression.head.text); if (!url.username && !url.password) return { url: url.origin }; } catch { /* reported below */ }
      }
    }
    if (ts.isBinaryExpression(expression) && expression.operatorToken.kind === ts.SyntaxKind.PlusToken && (ts.isStringLiteral(expression.right) || ts.isNoSubstitutionTemplateLiteral(expression.right)) && expression.right.text.startsWith("/")) return urlOrigin(expression.left);
    return undefined;
  };
  const visit = (node: ts.Node): void => {
    if (ts.isParameter(node) || ts.isVariableDeclaration(node)) {
      if (bindingNames(node.name).includes(context)) throw new Error("middleware context binding cannot be shadowed");
      if (bindingNames(node.name).some(name => aliases.has(name) || handles.has(name))) throw new Error("middleware config capability bindings cannot be shadowed");
    }
    if (ts.isIdentifier(node) && node.text === context && !(ts.isPropertyAccessExpression(node.parent) && node.parent.expression === node)) throw new Error("middleware context cannot escape through an alias or helper argument; call capabilities directly");
    if (ts.isVariableDeclaration(node) && node.initializer) {
      const resource = resourcePath(node.initializer);
      if (resource && ts.isIdentifier(node.name)) {
        if (!ts.isVariableDeclarationList(node.parent) || !(node.parent.flags & ts.NodeFlags.Const)) throw new Error("middleware resource handles require immutable const bindings");
        handles.set(node.name.text, resource);
      }
      const path = configPath(node.initializer);
      if (path) {
        if (!ts.isVariableDeclarationList(node.parent) || !(node.parent.flags & ts.NodeFlags.Const)) throw new Error("middleware config aliases used for capabilities must be immutable const bindings");
        if (ts.isIdentifier(node.name)) aliases.set(node.name.text, path);
        if (ts.isObjectBindingPattern(node.name)) for (const element of node.name.elements) {
          if (!ts.isIdentifier(element.name) || element.dotDotDotToken || element.initializer || (element.propertyName && !ts.isIdentifier(element.propertyName) && !ts.isStringLiteral(element.propertyName))) throw new Error("middleware config capability aliases require simple const destructuring");
          aliases.set(element.name.text, [...path, element.propertyName ? element.propertyName.text : element.name.text]);
        }
      }
    }
    if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)) {
      const callee = node.expression;
      if (callee.name.text === "variants" && contextMember(callee.expression, "target")) {
        if (!node.arguments.length || node.arguments.some(arg => !ts.isStringLiteral(arg))) throw new Error("middleware variants require a non-empty list of literal keys; dynamic resource allocation is unsupported");
        for (const argument of node.arguments) {
          const key = (argument as ts.StringLiteral).text;
          if (!/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(key) || variants.includes(key)) throw new Error("middleware variant keys must be unique DNS labels of at most 63 characters");
          variants.push(key);
        }
      }
      if (contextMember(callee, "fetch")) {
        const origin = node.arguments[0] && urlOrigin(node.arguments[0]);
        if (!origin) throw new Error("middleware fetch origin must be an absolute HTTPS literal or an immutable config URL with only path/query construction");
        egress.push(origin);
      }
      if (callee.name.text === "routeTo" || callee.name.text === "target") {
        const path = resourcePath(callee.expression);
        if (!path?.length) throw new Error("middleware Service operations require a direct immutable config Service handle");
        serviceReads.push(path);
        if (callee.name.text === "routeTo") services.push(path);
      }
      if (callee.name.text === "apply" && node.arguments.length) {
        const overrides = node.arguments[0]!;
        if (node.arguments.length !== 1 || !ts.isObjectLiteralExpression(overrides) || overrides.properties.some(item => !ts.isPropertyAssignment(item) || nameOf(item.name) !== "replicas")) throw new Error("middleware apply overrides must be a literal { replicas } object; dynamic or unreviewed fields are unsupported");
        if (overrides.properties.length) applyFields.add("spec.replicas");
      }
    }
    if (ts.isPropertyAccessExpression(node) && contextMember(node, "fetch") && !(ts.isCallExpression(node.parent) && node.parent.expression === node)) throw new Error("middleware fetch must be called directly on its context; aliases and indirect calls are unsupported");
    if (ts.isPropertyAccessExpression(node) && contextMember(node, "target") && !ts.isPropertyAccessExpression(node.parent)) throw new Error("middleware target capabilities must be accessed directly; aliases are unsupported");
    ts.forEachChild(node, visit);
  };
  // The root context parameter is allowed; body-local shadowing is not.
  ts.forEachChild(fn.body!, visit);
  if (!variants.length) throw new Error(`middleware ${source.fileName} must declare finite variants with context.target.variants(...)`);
  const uniquePaths = (paths: readonly (readonly string[])[]): readonly (readonly string[])[] => [...new Map(paths.map(path => [JSON.stringify(path), path])).values()];
  return { variants, egress, services: uniquePaths(services), serviceReads: uniquePaths(serviceReads), applyFields: [...applyFields] };
}

export type MiddlewareBinding = MiddlewareDraft;

/** Pure source lowering; native validation must independently verify every derived identity. */
export function lowerMiddlewares(ir: ApsidesIR, bindings: readonly MiddlewareBinding[]): ApsidesIR {
  if (!bindings.length) return ir;
  const resources = [...ir.resources];
  const middlewares: MiddlewareDeclaration[] = [...ir.middlewares ?? []];
  const claimed = new Set(middlewares.map(item => item.target.id));
  const dnsLabel = (value: string): boolean => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(value);
  const valueAt = (config: MiddlewareConfigValue, path: readonly string[]): MiddlewareConfigValue => {
    let value = config;
    for (const key of path) {
      if (!value || typeof value !== "object" || Array.isArray(value) || !Object.hasOwn(value, key)) throw new Error(`middleware config capability path is missing: ${path.join(".")}`);
      value = (value as { readonly [key: string]: MiddlewareConfigValue })[key]!;
    }
    return value;
  };
  for (const binding of bindings) {
    const index = resources.findIndex(resource => resource.id === binding.target);
    const target = resources[index];
    if (!target || target.kind !== "Deployment" || target.desired.kind !== "Deployment" || claimed.has(target.id)) throw new Error("middleware target must be a unique ordinary Deployment template");
    if (ir.reactions.some(reaction => reaction.target === target.id)) throw new Error("middleware and rolloutOn cannot both own a Deployment template");
    claimed.add(target.id);
    const template = target.desired as DeploymentDefinition & { readonly apiVersion: "apps/v1"; readonly kind: "Deployment" };
    const id = `${target.id}-middleware`;
    if (!dnsLabel(id)) throw new Error("middleware target id leaves no room for its bounded middleware identity");
    const reserved = ["apsides.dev/middleware", "apsides.dev/variant"];
    for (const labels of [template.spec.selector.matchLabels, template.spec.template.metadata.labels]) {
      if (reserved.some(key => Object.hasOwn(labels, key))) throw new Error("middleware template uses reserved identity labels");
    }
    const variants: MiddlewareDeclaration["variants"][number][] = [];
    const children: ResourceDeclaration[] = [];
    for (const key of binding.reference.variants) {
      const resource = `${target.id}-${key}`;
      const name = `${target.name}-${key}`;
      if (!dnsLabel(key) || !dnsLabel(resource) || !dnsLabel(name)) throw new Error("middleware variant identities must be DNS labels of at most 63 characters");
      if (variants.some(item => item.key === key)) throw new Error("middleware variant keys must be unique");
      const desired = structuredClone(template);
      const labels = { "apsides.dev/middleware": id, "apsides.dev/variant": key };
      const child: ResourceDeclaration = {
        ...target, id: resource, name, middlewareOwner: id,
        desired: { ...desired, metadata: { ...desired.metadata, name }, spec: { ...desired.spec, selector: { ...desired.spec.selector, matchLabels: { ...desired.spec.selector.matchLabels, ...labels } }, template: { ...desired.spec.template, metadata: { ...desired.spec.template.metadata, labels: { ...desired.spec.template.metadata.labels, ...labels } } } } },
      };
      if (resources.some(existing => existing.id === resource || (existing.apiVersion === child.apiVersion && existing.kind === child.kind && existing.namespace === child.namespace && existing.name === child.name))) throw new Error("middleware variant collides with an existing managed resource");
      variants.push({ key, resource });
      children.push(child);
    }
    if (!variants.length) throw new Error("middleware requires at least one finite variant");
    const services = new Set<string>();
    const serviceReads = new Set<string>();
    const resolveService = (path: readonly string[]): { index: number; service: ResourceDeclaration } => {
      const value = valueAt(binding.config, path);
      if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== 1 || typeof (value as Record<string, unknown>).$resource !== "string") throw new Error("middleware routing config requires a serialized managed Service reference");
      const resource = (value as { readonly $resource: string }).$resource;
      const serviceIndex = resources.findIndex(item => item.id === resource);
      const service = resources[serviceIndex];
      if (!service || service.kind !== "Service" || service.namespace !== target.namespace) throw new Error("middleware Service must share the target namespace");
      return { index: serviceIndex, service };
    };
    for (const path of binding.reference.serviceReads) {
      serviceReads.add(resolveService(path).service.id);
    }
    for (const path of binding.reference.services) {
      const { index: serviceIndex, service } = resolveService(path);
      const resource = service.id;
      if (!serviceReads.has(resource)) throw new Error("middleware writable Services must also declare read authority");
      if (service.middlewareSelectorOwner && service.middlewareSelectorOwner !== id) throw new Error("middleware Service must have one routing owner");
      services.add(resource);
      resources[serviceIndex] = { ...service, middlewareSelectorOwner: id };
    }
    const egress = new Map<string, { readonly host: string; readonly port: number }>();
    for (const effect of binding.reference.egress) {
      const value = "url" in effect ? effect.url : valueAt(binding.config, effect.config);
      if (typeof value !== "string") throw new Error("middleware fetch origin config must be a literal HTTPS URL string");
      let url: URL;
      try { url = new URL(value); } catch { throw new Error("middleware fetch origin config must be an absolute HTTPS URL"); }
      if (url.protocol !== "https:" || url.username || url.password || !/^(?=.*[a-z])(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/.test(url.hostname) || url.hostname.endsWith(".localhost")) throw new Error("middleware fetch origin must be an HTTPS DNS hostname without credentials");
      const port = Number(url.port || 443);
      egress.set(`${url.hostname}:${port}`, { host: url.hostname, port });
    }
    resources.splice(index, 1, ...children);
    middlewares.push({ id, target, module: binding.reference.module, export: binding.reference.export, config: binding.config, variants, services: [...services].sort(), ...(serviceReads.size ? { serviceReads: [...serviceReads].sort() } : {}), egress: [...egress.values()].sort((a, b) => a.host < b.host ? -1 : a.host > b.host ? 1 : a.port - b.port), applyFields: binding.reference.applyFields, bundleSha256: "", source: binding.reference.source });
  }
  return { ...ir, resources, middlewares };
}

function validateRuntimeClosure(entry: string, sources: ReadonlyMap<string, ts.SourceFile>): ReadonlySet<string> {
  const pending = [entry];
  const visited = new Set<string>();
  while (pending.length) {
    const file = pending.pop()!;
    if (visited.has(file)) continue;
    visited.add(file);
    const source = sources.get(file)!;
    const visit = (node: ts.Node): void => {
      if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) throw new Error("middleware dynamic imports are unsupported; lock the complete static runtime closure");
      ts.forEachChild(node, visit);
    };
    visit(source);
    for (const statement of source.statements) {
      if (!ts.isImportDeclaration(statement) && !ts.isExportDeclaration(statement)) continue;
      const specifier = statement.moduleSpecifier;
      if (!specifier || !ts.isStringLiteral(specifier)) continue;
      if (ts.isImportDeclaration(statement) && statement.importClause?.isTypeOnly && (specifier.text === sdk || specifier.text === `${sdk}/middleware`)) continue;
      if (!specifier.text.startsWith(".")) throw new Error(`middleware imports must be locked local modules or SDK types: ${specifier.text}`);
      pending.push(resolveLocked(file, specifier.text, sources));
    }
  }
  return visited;
}

/** Middleware replay cannot depend on ambient clocks, randomness or GC timing. */
export function rejectMiddlewareGlobals(sources: ReadonlyMap<string, string>, modules: readonly string[]): void {
  const parsed = new Map([...sources].map(([path, text]) => [path, ts.createSourceFile(path, text, ts.ScriptTarget.Latest, true)]));
  const disabled = new Set(["Date", "Intl", "performance", "Temporal", "crypto", "WeakRef", "FinalizationRegistry", "SharedArrayBuffer"]);
  const files = new Set(modules.flatMap(module => [...validateRuntimeClosure(module, parsed)]));
  const fail = (file: string, name: string): never => { throw new Error(`middleware module ${file} uses ${name}, which durable replay does not provide; use declared context effects instead of ambient time or randomness`); };
  const isKey = (node: ts.Identifier): boolean => {
    const parent = node.parent;
    return (ts.isPropertyAccessExpression(parent) && parent.name === node && !(ts.isIdentifier(parent.expression) && parent.expression.text === "globalThis")) ||
      ((ts.isPropertyAssignment(parent) || ts.isMethodDeclaration(parent) || ts.isPropertyDeclaration(parent)) && parent.name === node);
  };
  for (const file of files) {
    const visit = (node: ts.Node): void => {
      if (ts.isTypeNode(node)) return;
      if (ts.isIdentifier(node) && !isKey(node)) {
        if (disabled.has(node.text)) fail(file, node.text);
        if (node.text === "Math") {
          const parent = node.parent;
          if (ts.isPropertyAccessExpression(parent) && parent.expression === node) {
            if (parent.name.text === "random") fail(file, "Math.random");
          } else if (ts.isElementAccessExpression(parent) && parent.expression === node && ts.isStringLiteral(parent.argumentExpression) && parent.argumentExpression.text !== "random") {
            // Statically named deterministic Math operation.
          } else fail(file, "an indirect Math operation");
        }
        if (node.text === "globalThis") {
          const parent = node.parent;
          if (!(ts.isPropertyAccessExpression(parent) && parent.expression === node) && !(ts.isElementAccessExpression(parent) && parent.expression === node && ts.isStringLiteral(parent.argumentExpression))) fail(file, "an indirect globalThis operation");
        }
      }
      if (ts.isPropertyAccessExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === "globalThis" && (disabled.has(node.name.text) || node.name.text === "Math")) fail(file, `globalThis.${node.name.text}`);
      if (ts.isElementAccessExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === "globalThis" && ts.isStringLiteral(node.argumentExpression) && (disabled.has(node.argumentExpression.text) || node.argumentExpression.text === "Math")) fail(file, `globalThis[${node.argumentExpression.text}]`);
      ts.forEachChild(node, visit);
    };
    visit(parsed.get(file)!);
  }
}
