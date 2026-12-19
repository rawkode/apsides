//! Resolve the build user once, then probe and compile with the same identity.
use super::{
    CARGO_HOME, CompileInputs, HOSTNAME, PROBE_TIMEOUT, TARGET, WORKDIR, check_mounts,
    container_name, fail, host_ids, unmountable,
};
use crate::{Result, command::Run};
use container::{Engine, Mount, RunSpec, User};
use std::collections::BTreeMap;

/// The image, isolation and environment shared by every builder invocation.
pub(super) struct BuilderProcess<'a> {
    pub inputs: &'a CompileInputs<'a>,
    pub rootless: bool,
    pub environment: &'a BTreeMap<String, String>,
}

impl BuilderProcess<'_> {
    pub(super) fn command(
        &self,
        user: User,
        mounts: &[Mount],
        name: &str,
        entrypoint: &str,
        args: &[&str],
    ) -> Result<Run> {
        let engine = self.inputs.engine;
        check_mounts(engine, mounts)?;
        let invocation = container::run_args(
            engine,
            &RunSpec {
                name,
                image: &self.inputs.builder.id,
                platform: self.inputs.platform.as_str(),
                hostname: HOSTNAME,
                workdir: WORKDIR,
                user,
                rootless: self.rootless,
                mounts,
                env: self.environment,
                entrypoint,
                args,
            },
        )
        .map_err(|container::RunError::MountPath(path)| unmountable(engine, &path))?;
        Ok(Run::new(self.inputs.engine_program, invocation))
    }

    pub(super) fn user(&self, mounts: &[Mount]) -> Result<User> {
        let (uid, gid) = host_ids()?;
        if self.inputs.engine != Engine::Docker || !self.rootless {
            return Ok(User::HostIds { uid, gid });
        }

        // A local rootless daemon usually maps the invoking user to container
        // root. With ID-mapped bind mounts the numeric host IDs can survive.
        // Ask the pinned builder about only the two output directories. It
        // cannot write either of them or read the build context in this run.
        let outputs: Vec<_> = mounts
            .iter()
            .filter(|m| !m.read_only)
            .map(|m| Mount {
                read_only: true,
                ..m.clone()
            })
            .collect();
        let name = container_name();
        let result = self
            .command(
                User::Root,
                &outputs,
                &name,
                "/usr/bin/stat",
                &["-c", "%u:%g", TARGET, CARGO_HOME],
            )?
            .timeout(PROBE_TIMEOUT)
            .on_timeout(container::remove_args(&name))
            .capture()
            .map_err(|failure| fail(failure.describe("Docker bind mount ownership probe", 4)))?;
        mapped_user(&result.stdout, uid, gid)
    }
}

// Never turn arbitrary IDs from a tool into the account selected for Cargo.
fn mapped_user(output: &[u8], uid: u32, gid: u32) -> Result<User> {
    match output {
        b"0:0\n0:0\n" => Ok(User::Root),
        pair if pair == format!("{uid}:{gid}\n{uid}:{gid}\n").as_bytes() => {
            Ok(User::HostIds { uid, gid })
        }
        _ => Err(fail(
            "rootless Docker must present both the target and Cargo home as owned by the invoking user or both as container root",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_outputs_must_identify_the_same_supported_account() -> Result<()> {
        let select = |output: &[u8]| mapped_user(output, 1000, 100);
        assert_eq!(select(b"0:0\n0:0\n")?, User::Root);
        assert_eq!(
            select(b"1000:100\n1000:100\n")?,
            User::HostIds {
                uid: 1000,
                gid: 100
            }
        );
        for bad in [
            "",
            "0:0\n",
            "1000:100\n0:0\n",
            "0:0\n1000:100\n",
            "1001:100\n1001:100\n",
            "1000:0\n1000:0\n",
            "65534:65534\n65534:65534\n",
            "0:0\n0:0\nextra",
            " 0:0\n0:0\n",
        ] {
            assert!(select(bad.as_bytes()).is_err(), "{bad:?}");
        }
        Ok(())
    }
}
