//! Run trusted compiler assets with the pinned, offline Bun toolchain.

use crate::{Result, assets};
use std::{env, fs, process::Command};

/// Author paths are supplied as absolute arguments. Starting in the verified
/// asset root prevents a project's bunfig, preloads, .env or tsconfig from
/// changing the compiler. Only QuickJS-Wasm evaluates author JavaScript.
pub fn script(entry: &str) -> Result<Command> {
    let root = assets::root()?;
    let path = root.join("packages/compiler/src").join(entry);
    if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        return Err("Apsides compiler assets are unavailable".into());
    }
    let mut command = Command::new("bun");
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("BUN_RUNTIME_TRANSPILER_CACHE_PATH", "0")
        .args(["--no-env-file", "--no-install", "--config=bunfig.toml"])
        .arg(path);
    Ok(command)
}

/// Forward transport configuration only for an explicit HTTPS import.
pub fn network(command: &mut Command) {
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NODE_EXTRA_CA_CERTS",
    ] {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
}
