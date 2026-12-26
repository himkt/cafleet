use crate::error::CafleetError;
use std::path::Path;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub(crate) struct Settings {
    pub(crate) database_url: String,
    pub(crate) database_url_explicit: bool,
}

impl Settings {
    /// Selects `--database-url` verbatim, or the running version's default database; the default
    /// is the only place the home directory is expanded.
    pub(crate) fn new(database_url: Option<String>) -> Result<Settings, CafleetError> {
        let database_url_explicit = database_url.is_some();
        let database_url = match database_url {
            Some(url) => url,
            None => default_database_url()?,
        };
        Ok(Settings {
            database_url,
            database_url_explicit,
        })
    }

    pub(crate) fn explicit_database_url(&self) -> Option<&str> {
        self.database_url_explicit
            .then_some(self.database_url.as_str())
    }
}

pub(crate) fn default_database_url() -> Result<String, CafleetError> {
    let home = home_dir().map_err(|cause| {
        CafleetError::App(format!(
            "{}; cannot derive the default database path",
            cause.message()
        ))
    })?;
    Ok(format!(
        "sqlite:///{}/.local/share/cafleet/cafleet_{}.db",
        home.display(),
        crate::cli::VERSION
    ))
}

pub(crate) fn non_default_database_url(
    canonical_path: &str,
    default_url: &str,
) -> Result<Option<String>, CafleetError> {
    let default_path = crate::db::database_path(default_url)?;
    let is_default = std::fs::canonicalize(default_path)
        .is_ok_and(|default| default == Path::new(canonical_path));
    Ok((!is_default).then(|| format!("sqlite:///{canonical_path}")))
}

#[cfg(test)]
impl Settings {
    pub(crate) fn for_database(path: &std::path::Path) -> Settings {
        Settings::new(Some(format!("sqlite:///{}", path.display()))).unwrap()
    }
}

pub(crate) type EnvLookup<'a> = &'a dyn Fn(&str) -> Result<Option<String>, CafleetError>;

pub(crate) fn process_env(name: &str) -> Result<Option<String>, CafleetError> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(CafleetError::App(format!("{name} is not valid UTF-8")))
        }
    }
}

/// opencode discovers skills only at fixed paths, so the skills base ignores
/// every variable.
pub(crate) fn opencode_skills_base(home: &Path) -> PathBuf {
    home.join(".config/opencode")
}

pub(crate) fn home_dir() -> Result<PathBuf, CafleetError> {
    let home = process_env("HOME")?.ok_or_else(|| CafleetError::App("HOME is not set".into()))?;
    require_absolute("HOME", &home)?;
    Ok(PathBuf::from(home))
}

pub(crate) fn require_absolute(var: &str, value: &str) -> Result<(), CafleetError> {
    if Path::new(value).is_absolute() {
        Ok(())
    } else {
        Err(CafleetError::App(format!(
            "{var} must be an absolute path (got '{value}')"
        )))
    }
}

pub(crate) fn resolve(
    var: &str,
    env: EnvLookup,
    default: PathBuf,
) -> Result<PathBuf, CafleetError> {
    match env(var)? {
        None => Ok(default),
        Some(value) => {
            require_absolute(var, &value)?;
            Ok(PathBuf::from(value))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Settings, non_default_database_url};

    #[test]
    fn canonical_default_database_is_omitted_even_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let database = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        let alias = dir.path().join("default.db");
        let canonical = database.path().canonicalize().unwrap();
        let path = canonical.to_str().unwrap();
        let default = Settings::for_database(&alias).database_url;
        let explicit = non_default_database_url(path, &default).unwrap();
        assert_eq!(explicit, Some(format!("sqlite:///{path}")));
        std::os::unix::fs::symlink(path, alias).unwrap();
        assert_eq!(non_default_database_url(path, &default).unwrap(), None);
        let other = tempfile::NamedTempFile::new().unwrap();
        let url = Settings::for_database(other.path()).database_url;
        assert_eq!(non_default_database_url(path, &url).unwrap(), explicit);
    }

    #[test]
    fn only_the_versioned_default_expands_home() {
        let home = std::env::var("HOME").unwrap();
        let version = env!("CARGO_PKG_VERSION");
        let expected = format!("sqlite:///{home}/.local/share/cafleet/cafleet_{version}.db");
        let default = Settings::new(None).unwrap();
        assert!(!default.database_url_explicit);
        assert_eq!(default.database_url, expected);
        let url = "sqlite:///~/custom.db";
        let explicit = Settings::new(Some(url.into())).unwrap();
        assert!(explicit.database_url_explicit);
        assert_eq!(explicit.database_url, url);
    }

    #[test]
    #[ignore = "owned HOME subprocess entry"]
    fn home_lookup_child() {
        let explicit = Settings::new(Some("sqlite:///explicit.db".into())).unwrap();
        assert_eq!(explicit.database_url, "sqlite:///explicit.db");
        let error = super::home_dir().unwrap_err();
        eprintln!("{error}");
        std::process::exit(error.exit_code());
    }

    #[test]
    fn invalid_home_is_rejected_without_affecting_explicit_database_selection() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::process::Command;

        let cases = [
            ("unset", None, "HOME is not set"),
            (
                "empty",
                Some(OsString::new()),
                "HOME must be an absolute path",
            ),
            (
                "relative",
                Some("relative".into()),
                "HOME must be an absolute path",
            ),
            (
                "non-UTF-8",
                Some(OsString::from_vec(vec![b'/', 0xff])),
                "HOME is not valid UTF-8",
            ),
        ];
        for (case, home, diagnostic) in cases {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.env_remove("HOME");
            if let Some(home) = home {
                command.env("HOME", home);
            }
            let child = crate::cli::test_support::run_test_child(
                &mut command,
                test_path!(home_lookup_child),
            );
            assert_eq!(child.status.code(), Some(1), "{case}: {child:?}");
            let stderr = String::from_utf8(child.stderr).unwrap();
            assert!(stderr.starts_with(diagnostic), "{case}: {stderr}");
        }
    }
}
