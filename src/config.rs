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
    process_env("HOME")?
        .map(PathBuf::from)
        .ok_or_else(|| CafleetError::App("HOME is not set".into()))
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
    use crate::config::*;

    #[test]
    fn non_default_database_url_is_none_only_for_the_canonical_default_path() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("fleet.db");
        let other = dir.path().join("other.db");
        std::fs::File::create(&database).unwrap();
        std::fs::File::create(&other).unwrap();
        let canonical = database.canonicalize().unwrap();
        let canonical_path = canonical.to_str().unwrap();
        let url = format!("sqlite:///{canonical_path}");
        let cases = [
            ("same file", database, None),
            ("another file", other.clone(), Some(url.clone())),
            (
                "missing file",
                dir.path().join("missing.db"),
                Some(url.clone()),
            ),
            (
                "non-directory component",
                other.join("default.db"),
                Some(url),
            ),
        ];
        for (name, default_path, expected) in cases {
            let default_url = format!("sqlite:///{}", default_path.display());
            assert_eq!(
                non_default_database_url(canonical_path, &default_url)
                    .unwrap_or_else(|error| panic!("{name}: {error:?}")),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn settings_select_the_supplied_database_url_verbatim_or_the_running_versions_default() {
        let default = format!(
            "sqlite:///{}/.local/share/cafleet/cafleet_{}.db",
            std::env::var("HOME").unwrap(),
            env!("CARGO_PKG_VERSION")
        );
        assert!(
            !default.contains('~'),
            "the default URL expands the home directory at startup"
        );
        for (name, settings, url, explicit) in [
            (
                "omitted URL",
                Settings::new(None).unwrap(),
                default.clone(),
                false,
            ),
            (
                "supplied URL without ~ expansion",
                Settings::new(Some("sqlite:///~/custom/path.db".to_string())).unwrap(),
                "sqlite:///~/custom/path.db".to_owned(),
                true,
            ),
            (
                "supplied absolute URL",
                Settings::new(Some("sqlite:///tmp/fleet.db".to_string())).unwrap(),
                "sqlite:///tmp/fleet.db".to_owned(),
                true,
            ),
            (
                "supplied URL naming the default database",
                Settings::new(Some(default_database_url().unwrap())).unwrap(),
                default.clone(),
                true,
            ),
            (
                "database path supplied through for_database",
                Settings::for_database(Path::new("/tmp/fleet.db")),
                "sqlite:////tmp/fleet.db".to_owned(),
                true,
            ),
        ] {
            assert_eq!(settings.database_url, url, "{name}");
            assert_eq!(settings.database_url_explicit, explicit, "{name}");
        }
    }

    use std::path::Path;

    #[test]
    fn require_absolute_rejects_non_absolute_values() {
        require_absolute("CODEX_HOME", "/srv/codex").unwrap();
        for value in ["relative", "", "./codex", "~/codex"] {
            assert_eq!(
                require_absolute("CODEX_HOME", value).unwrap_err().message(),
                format!("CODEX_HOME must be an absolute path (got '{value}')")
            );
        }
    }
}
