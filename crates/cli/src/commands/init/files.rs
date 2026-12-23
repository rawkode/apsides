//! Contents written into a fresh authoring project.
//!
//! Project templates are real `.tsx` and `.json` files under `templates/` so
//! they stay readable and formattable as the languages they are. They sit
//! inside `src/` because the distribution source closure is exactly the tracked
//! `crates/*/src` tree. The SDK is embedded from the canonical authoring
//! package. Its generated Kubernetes modules are not in Git, so init copies those
//! from the compiler assets.

pub(super) const PROGRAM: &str = include_str!("templates/program.tsx");
pub(super) const GITOPS: &str = include_str!("templates/gitops.tsx");
pub(super) const VALUES: &str = include_str!("templates/release.values.json");

pub(super) const PROJECT_FILES: &[(&str, &str)] = &[
    ("tsconfig.json", include_str!("templates/tsconfig.json")),
    (".gitignore", ".aps/\n"),
];

pub(super) const SDK_FILES: &[(&str, &str)] = &[
    (
        "http-service.ts",
        include_str!("../../../../../packages/kubernetes/src/http-service.ts"),
    ),
    (
        "index.ts",
        include_str!("../../../../../packages/kubernetes/src/index.ts"),
    ),
    (
        "model.ts",
        include_str!("../../../../../packages/kubernetes/src/model.ts"),
    ),
    (
        "policies.ts",
        include_str!("../../../../../packages/kubernetes/src/policies.ts"),
    ),
    (
        "workloads.ts",
        include_str!("../../../../../packages/kubernetes/src/workloads.ts"),
    ),
    (
        "runtime.ts",
        include_str!("../../../../../packages/kubernetes/src/runtime.ts"),
    ),
    (
        "compiler.ts",
        include_str!("../../../../../packages/kubernetes/src/compiler.ts"),
    ),
    (
        "jsx-runtime.ts",
        include_str!("../../../../../packages/kubernetes/src/jsx-runtime.ts"),
    ),
    (
        "jsx-dev-runtime.ts",
        include_str!("../../../../../packages/kubernetes/src/jsx-dev-runtime.ts"),
    ),
    (
        "handler.ts",
        include_str!("../../../../../packages/kubernetes/src/handler.ts"),
    ),
];
