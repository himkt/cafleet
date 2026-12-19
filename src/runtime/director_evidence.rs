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
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::symlink;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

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

    #[test]
    #[ignore = "owned subprocess for shell exec identity verification"]
    fn inspect_shell_exec_identity_child() {
        let directory = std::env::current_dir().unwrap();
        let image = directory.join("native").canonicalize().unwrap();
        let shim = executable_stub(
            &directory,
            "shim",
            "printf 'shim ready\n'\nIFS= read -r proceed || exit 1\nexec \"$1\"",
        );
        let mut child = Command::new(shim)
            .arg(&image)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), "shim ready");
        let pid = i64::from(child.id());
        let generation = ProcessIdentity::read(pid).unwrap().unwrap();
        let shell = super::executable_identity(pid).unwrap();

        input.write_all(b"exec\n").unwrap();
        line.clear();
        output.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), "native ready");
        assert_eq!(ProcessIdentity::read(pid).unwrap().unwrap(), generation);
        assert_ne!(super::executable_identity(pid).unwrap(), shell);
        assert!(!directory.join("version-probe").exists());

        let native = Native::verify(&generation, CodingAgent::Codex, Deadline::new()).unwrap();
        assert_eq!(native.agent, CodingAgent::Codex);
        assert_eq!(native.version, "0.177.3");
        assert_eq!(native.child, generation);
        assert_eq!(
            std::fs::read(directory.join("version-probe")).unwrap(),
            b"--version\n"
        );
        native.recheck().unwrap();
        input.write_all(b"q").unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn shell_shim_exec_keeps_the_child_generation_and_probes_the_absolute_native_image() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("native.c");
        let image = directory.path().join("native");
        std::fs::write(
            &source,
            r#"
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "--version") == 0) {
        FILE *marker = fopen("version-probe", "w");
        if (!marker) return 1;
        if (fprintf(marker, "%s\n", argv[1]) < 0 || fclose(marker) != 0) return 1;
        puts("codex-cli 0.177.3");
        return 0;
    }
    puts("native ready");
    fflush(stdout);
    return getchar() == 'q' ? 0 : 1;
}
"#,
        )
        .unwrap();
        let built = Command::new("cc")
            .arg(&source)
            .arg("-o")
            .arg(&image)
            .output()
            .unwrap();
        assert!(built.status.success(), "{built:?}");
        symlink(&image, directory.path().join("codex")).unwrap();

        let output = run_test_child(
            Command::new(std::env::current_exe().unwrap())
                .current_dir(directory.path())
                .env("PATH", directory.path()),
            test_path!(inspect_shell_exec_identity_child),
        );
        assert!(output.status.success(), "{output:?}");
    }
}
