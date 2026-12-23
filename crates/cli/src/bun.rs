//! Run trusted compiler assets with the pinned, offline Bun toolchain.

use crate::{Result, assets};
use std::{
    env, fs,
    io::{BufWriter, Write as _},
    process::{Command, ExitStatus, Stdio},
};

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
        // Bun can enable O_NONBLOCK even when it writes nothing. An
        // inherited pipe shares those flags with our JSON reporter, so
        // reserve it for scripts that own the entire command output.
        .stdout(Stdio::null())
        .current_dir(root)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("BUN_RUNTIME_TRANSPILER_CACHE_PATH", "0")
        .args(["--no-env-file", "--no-install", "--config=bunfig.toml"])
        .arg(path);
    Ok(command)
}

/// Send one bounded data request to a trusted tool, never as shell arguments.
pub fn with_json(command: &mut Command, input: &impl serde::Serialize) -> Result<ExitStatus> {
    let mut child = command.stdin(Stdio::piped()).spawn()?;
    let write = (|| -> Result<()> {
        let mut pipe = BufWriter::new(child.stdin.take().ok_or("missing Bun pipe")?);
        serde_json::to_writer(&mut pipe, input)?;
        Ok(pipe.flush()?)
    })();
    let status = child.wait()?;
    write?;
    Ok(status)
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
