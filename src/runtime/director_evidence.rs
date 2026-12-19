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
        match std::env::var("CAFLEET_TEST_DIRECTOR_IMAGE").unwrap().as_str() {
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
