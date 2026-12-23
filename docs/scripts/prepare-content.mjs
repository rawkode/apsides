import { mkdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import { dirname, join, posix } from "node:path";

const outputRoot = ".generated-content/docs";

const pages = [
  ["index.md", "index.md"],
  ["404.md", "404.md"],
  ["getting-started.md", "getting-started.md"],
  ["concepts/architecture.md", "concepts/architecture.md"],
  ["concepts/inventory-prune-upgrades.md", "concepts/inventory-prune-upgrades.md"],
  ["guides/typescript-authoring.md", "guides/typescript-authoring.md"],
  ["guides/gitops.md", "guides/gitops.md"],
  ["guides/policies.md", "guides/policies.md"],
  ["guides/tool-choices.md", "guides/tool-choices.md"],
  ["guides/build-and-deploy.md", "guides/build-and-deploy.md"],
  ["guides/environment-delivery.md", "guides/environment-delivery.md"],
  ["guides/custom-resources.md", "guides/custom-resources.md"],
  ["guides/surface-diff.md", "guides/surface-diff.md"],
  ["guides/event-handlers.md", "guides/event-handlers.md"],
  ["reference/index.md", "reference/index.md"],
];

const references = [
  ["ROADMAP.md", "roadmap.md", "Environment-first GitOps roadmap"],
  ["reference/ACCEPTANCE.md", "reference/acceptance.md", "Acceptance suite"],
  ["reference/ARTIFACT-RESOLUTION.md", "reference/artifact-resolution.md", "Optional OCI release retrieval"],
  ["reference/AUDIT.md", "reference/audit.md", "Transition audit history"],
  ["reference/CLI-DISTRIBUTION.md", "reference/cli-distribution.md", "CLI distribution"],
  ["reference/DEPLOYMENT-CONTRACT.md", "reference/deployment-contract.md", "Provider-neutral deployment protocol"],
  ["reference/DEPLOYMENT-PERMISSIONS.md", "reference/deployment-permissions.md", "Deployment permissions"],
  ["reference/INVENTORY.md", "reference/inventory.md", "Resource inventory"],
  ["reference/IR-CONTRACT.md", "reference/ir-contract.md", "IR contract"],
  ["reference/OCI-PACKAGING.md", "reference/oci-packaging.md", "Native controller OCI packaging"],
  ["reference/PLATFORM-CONTRACT.md", "reference/platform-contract.md", "Platform contract"],
  ["reference/REVIEW-CONTRACT.md", "reference/review-contract.md", "Deployment review contract"],
  ["reference/SPEC.md", "reference/spec.md", "Apsides specification"],
  ["reference/STATE-CAPACITY.md", "reference/state-capacity.md", "State capacity admission"],
  ["reference/STATUS.md", "reference/status.md", "Apsides implementation status"],
  ["reference/TOOLCHAIN.md", "reference/toolchain.md", "Toolchain choices"],
];

// Canonical Markdown must also be navigable directly in a checkout. Map
// links between source files to site routes, and check repository links
// before generating the GitHub URLs skipped by the HTML link checker.
const routes = new Map([...pages, ...references].map(([source, target]) => [
  source,
  "/" + target.replace(/(^|\/)index\.md$/, "$1").replace(/\.md$/, "/"),
]));

const rewriteLinks = async (source, text) => {
  const files = new Set();
  const result = text.replace(/\]\((?!\/)([^\s:?#()]+)(#[^\s()]*)?\)/g, (link, href, fragment = "") => {
    const path = posix.join(posix.dirname(source), href);
    if (routes.has(path)) return "](" + routes.get(path) + fragment + ")";
    if (!path.startsWith("../") || path.startsWith("../../")) return link;
    files.add(path);
    return "](https://github.com/rawkode/apsides/blob/main/" + path.slice(3) + fragment + ")";
  });
  for (const path of files) {
    if (!(await stat(path)).isFile()) throw new Error(source + " must link to a repository file: " + path);
  }
  return result;
};

const withFrontmatter = (source, title) => {
  const withoutHeading = source.replace(/^# .+\n+/, "");
  const escapedTitle = JSON.stringify(title);
  return `---\ntitle: ${escapedTitle}\n---\n\n${withoutHeading}`;
};

const copy = async (sourcePath, targetPath, title) => {
  const source = await rewriteLinks(sourcePath, await readFile(sourcePath, "utf8"));
  const target = join(outputRoot, targetPath);
  await mkdir(dirname(target), { recursive: true });
  await writeFile(target, title ? withFrontmatter(source, title) : source);
};

await rm(".generated-content", { recursive: true, force: true });
await Promise.all([
  ...pages.map(([source, target]) => copy(source, target)),
  ...references.map(([source, target, title]) => copy(source, target, title)),
]);
