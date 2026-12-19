use super::ScreenSnapshot;
use super::director::director_profile;
use super::process::{ProcessIdentity, executable_identity};
use super::system::resolve_launch_executable;
use crate::coding_agent::catalog::DirectorPty;
use crate::coding_agent::detector::FrontendState;
use crate::coding_agent::{CodingAgent, Detector, ProfileCatalog};
use crate::error::{CafleetError, Result};
use crate::time::Deadline;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct Native {
    pub(crate) agent: CodingAgent,
    pub(crate) version: String,
    pub(crate) profile: &'static DirectorPty,
    child: ProcessIdentity,
    image: (u64, u64),
}

impl Native {
    pub(crate) fn verify(
        child: &ProcessIdentity,
        agent: CodingAgent,
        deadline: Deadline,
    ) -> Result<Self> {
        deadline.remaining()?;
        require_live(child)?;
        deadline.remaining()?;
        let cwd = std::env::current_dir().map_err(super::io_error)?;
        deadline.remaining()?;
        let executable = resolve_launch_executable(agent.name(), &cwd)?;
        deadline.remaining()?;
        let executable = executable.canonicalize().map_err(super::io_error)?;
        deadline.remaining()?;
        let metadata = executable.metadata().map_err(super::io_error)?;
        let image = (metadata.dev(), metadata.ino());
        deadline.remaining()?;
        require_image(child, image)?;
        deadline.remaining()?;
        let probe = ProbeImage::new(&executable, image)?;
        deadline.remaining()?;
        let probe_deadline = deadline
            .instant()
            .min(std::time::Instant::now() + Duration::from_secs(3));
        let version = agent.probe_native_version(&probe.path, probe_deadline);
        deadline.remaining()?;
        require_image(child, image)?;
        deadline.remaining()?;
        let current = executable.metadata().map_err(super::io_error)?;
        if (current.dev(), current.ino()) != image {
            return Err(changed_image());
        }
        let version = version?;
        let profile = director_profile(agent, &version)?;
        Ok(Self {
            agent,
            version,
            profile,
            child: child.clone(),
            image,
        })
    }

    pub(crate) fn recheck(&self) -> Result<()> {
        require_image(&self.child, self.image)
    }

    pub(crate) fn verify_screen(&self, screen: &ScreenSnapshot) -> Result<FrontendState> {
        Detector::new(ProfileCatalog::bundled(), self.agent, Some(&self.version))
            .verify_director_frontend(self.profile, screen)
    }
}

fn require_live(child: &ProcessIdentity) -> Result<()> {
    if !child.is_alive()? {
        return Err(CafleetError::App(
            "Director PTY child is no longer alive in its original process generation".into(),
        ));
    }
    Ok(())
}

fn require_image(child: &ProcessIdentity, image: (u64, u64)) -> Result<()> {
    require_live(child)?;
    if executable_identity(child.pid)? != image {
        return Err(changed_image());
    }
    require_live(child)
}

fn changed_image() -> CafleetError {
    CafleetError::App(
        "Director PTY child executable differs from the requested native executable on the launch PATH"
            .into(),
    )
}

struct ProbeImage {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    _file: std::fs::File,
}

impl ProbeImage {
    #[cfg(target_os = "linux")]
    fn new(path: &Path, image: (u64, u64)) -> Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;

        let file = std::fs::File::options()
            .read(true)
            .custom_flags(nix::libc::O_PATH)
            .open(path)
            .map_err(super::io_error)?;
        let metadata = file.metadata().map_err(super::io_error)?;
        if (metadata.dev(), metadata.ino()) != image {
            return Err(changed_image());
        }
        Ok(Self {
            path: PathBuf::from(format!(
                "/proc/{}/fd/{}",
                std::process::id(),
                file.as_raw_fd()
            )),
            _file: file,
        })
    }

    #[cfg(target_os = "macos")]
    fn new(path: &Path, image: (u64, u64)) -> Result<Self> {
        let metadata = path.metadata().map_err(super::io_error)?;
        if (metadata.dev(), metadata.ino()) != image {
            return Err(changed_image());
        }
        Ok(Self {
            path: path.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Native;
    use crate::cli::test_support::run_test_child;
    use crate::coding_agent::CodingAgent;
    use crate::coding_agent::test_support::executable_stub;
    use crate::runtime::ProcessIdentity;
    use crate::time::Deadline;
    use std::os::unix::fs::symlink;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    #[test]
    #[ignore = "owned subprocess for native Director identity tests"]
    fn inspect_native_identity_child() {
        let mut child = ProcessIdentity::current().unwrap();
        match std::env::var("CAFLEET_TEST_DIRECTOR_IMAGE")
            .unwrap()
            .as_str()
        {
            "stale generation" => child.start_identity.push_str(":stale"),
            "foreign image" | "matching symlink" => {}
            case => panic!("unknown test case: {case}"),
        }
        let error = Native::verify(&child, CodingAgent::Codex, Deadline::new())
            .err()
            .expect("the registration must fail");
        println!("{}", error.message());
    }

    fn verify_image(test_executable: &Path, directory: &Path, case: &str) -> String {
        let output = run_test_child(
            Command::new(test_executable)
                .arg0(directory.join("codex"))
                .current_dir(directory)
                .env("PATH", directory)
                .env("CAFLEET_TEST_DIRECTOR_IMAGE", case),
            test_path!(inspect_native_identity_child),
        );
        assert!(output.status.success(), "{case}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn backend_name_in_argv_cannot_override_the_kernel_image() {
        let directory = tempfile::tempdir().unwrap();
        let probe_marker = directory.path().join("probed");
        executable_stub(
            directory.path(),
            "codex",
            "printf 'probed\n' > probed\nprintf 'codex-cli 0.177.3\n'",
        );
        let output = verify_image(
            &std::env::current_exe().unwrap(),
            directory.path(),
            "foreign image",
        );
        assert!(output.contains("executable"), "{output}");
        assert!(!probe_marker.exists(), "{output}");
    }

    #[test]
    fn matching_symlink_reaches_the_probe_only_in_the_live_generation() {
        let directory = tempfile::tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        symlink(&executable, directory.path().join("codex")).unwrap();

        let live = verify_image(&executable, directory.path(), "matching symlink");
        assert!(live.contains("--version"), "{live}");

        let stale = verify_image(&executable, directory.path(), "stale generation");
        assert!(!stale.contains("--version"), "{stale}");
    }
}
