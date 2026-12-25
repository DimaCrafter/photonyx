use crate::config::read_json;
use json::JsonValue;
use photonyx_diag::{err, log, Context, Error};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Files in the root of a module that affect its build
pub const BUILD_FILES: [&str; 4] = ["build.zig", "build.zig.zon", "Cargo.toml", "build.rs"];

#[derive(Debug, PartialEq)]
pub enum Source {
    Path(PathBuf),
    File(PathBuf),
}

#[derive(Debug, PartialEq)]
pub struct ModuleConfig {
    pub name: String,
    pub source: Source,
    /// `db.<db>.driver` provided by the module
    pub driver: Option<String>,
}

/// `None` if the project has no `modules`
pub fn load_modules(project: &Path) -> Result<Option<Vec<ModuleConfig>>, Error> {
    let root = read_json(project)?;
    let base = project.parent().unwrap_or(Path::new(""));
    return parse_modules(&root["modules"], base).context(project.display().to_string());
}

fn parse_modules(value: &JsonValue, base: &Path) -> Result<Option<Vec<ModuleConfig>>, Error> {
    if value.is_null() {
        return Ok(None);
    }

    if !value.is_object() {
        return Err(err!("`modules`: expected an object"));
    }

    let mut result: Vec<ModuleConfig> = Vec::new();
    for (name, item) in value.entries() {
        let module = parse_module(name, item, base)?;
        let same_driver = result
            .iter()
            .find(|other| other.driver.is_some() && other.driver == module.driver);

        if let Some(other) = same_driver {
            return Err(err!(
                "`modules.{name}.driver`: already provided by `modules.{}`",
                other.name
            ));
        }

        result.push(module);
    }

    return Ok(Some(result));
}

fn parse_module(name: &str, item: &JsonValue, base: &Path) -> Result<ModuleConfig, Error> {
    if !item.is_object() {
        return Err(err!("`modules.{name}`: expected an object"));
    }

    // The name becomes a file name
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(err!("`modules.{name}`: invalid module name"));
    }

    let string = |key: &str| -> Result<Option<&str>, Error> {
        let value = &item[key];
        if value.is_null() {
            return Ok(None);
        }
        return value
            .as_str()
            .map(Some)
            .ok_or_else(|| err!("`modules.{name}.{key}`: expected a string"));
    };

    let source = match (string("path")?, string("file")?) {
        (Some(path), None) => Source::Path(base.join(path)),
        (None, Some(file)) => Source::File(base.join(file)),
        _ => return Err(err!("`modules.{name}`: expected either `path` or `file`")),
    };

    return Ok(ModuleConfig {
        name: name.to_owned(),
        source,
        driver: string("driver")?.map(str::to_owned),
    });
}

impl ModuleConfig {
    /// Absolute path of the library, built from the sources if needed
    pub fn library(&self, work_dir: &Path) -> Result<PathBuf, Error> {
        // `dlopen` searches a path without `/` in the system directories, hence `canonicalize`
        return match &self.source {
            Source::File(file) => fs::canonicalize(file).context(file.display().to_string()),
            Source::Path(path) => fs::canonicalize(path)
                .map_err(Error::from)
                .and_then(|dir| self.build(&dir, work_dir))
                .context(path.display().to_string()),
        };
    }

    pub fn lint(&self) -> Result<(), Error> {
        return match &self.source {
            Source::Path(dir) if dir.join("build.zig").is_file() => {
                lint_zig(&self.name, dir).context(dir.display().to_string())
            }
            _ => Ok(()),
        };
    }

    fn build(&self, dir: &Path, work_dir: &Path) -> Result<PathBuf, Error> {
        if dir.join("build.zig").is_file() {
            let prefix = create_work_dir(work_dir)?.join("build").join(&self.name);
            return build_zig(dir, &prefix);
        }
        if dir.join("Cargo.toml").is_file() {
            return build_cargo(dir);
        }

        return Err(err!(
            "no build.zig or Cargo.toml: use `file` for a built library"
        ));
    }
}

pub fn create_work_dir(path: &Path) -> Result<PathBuf, Error> {
    let create = || {
        fs::create_dir_all(path)?;
        fs::write(path.join(".gitignore"), "*\n")?;
        return fs::canonicalize(path);
    };

    return create().context(path.display().to_string());
}

fn lint_zig(name: &str, dir: &Path) -> Result<(), Error> {
    let steps = Command::new("zig")
        .args(["build", "--list-steps"])
        .current_dir(dir)
        .stderr(Stdio::inherit())
        .output()
        .context("zig")?;
    if !steps.status.success() {
        return Err(err!("zig build --list-steps: {}", steps.status));
    }

    if !has_step(&String::from_utf8_lossy(&steps.stdout), "lint") {
        log::warning(&format!(
            "`{name}` is not linted: no `lint` step, add `addLint` to build.zig"
        ));

        return Ok(());
    }

    let status = Command::new("zig")
        .args(["build", "lint"])
        .current_dir(dir)
        .status()
        .context("zig")?;
    if !status.success() {
        return Err(err!("zig build lint: {status}"));
    }

    return Ok(());
}

fn has_step(list: &str, name: &str) -> bool {
    return list
        .lines()
        .any(|line| line.split_whitespace().next() == Some(name));
}

fn build_zig(dir: &Path, prefix: &Path) -> Result<PathBuf, Error> {
    // A renamed library would stay next to the new one
    if prefix.exists() {
        fs::remove_dir_all(prefix).context(prefix.display().to_string())?;
    }

    let status = Command::new("zig")
        .args(["build", "--prefix"])
        .arg(prefix)
        .current_dir(dir)
        .status()
        .context("zig")?;
    if !status.success() {
        return Err(err!("zig build: {status}"));
    }

    // Windows libraries are installed to `bin`
    let mut libraries: Vec<PathBuf> = ["lib", "bin"]
        .iter()
        .filter_map(|name| fs::read_dir(prefix.join(name)).ok())
        .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
        .filter(|path| is_library(path))
        .collect();

    return match libraries.len() {
        0 => Err(err!(
            "no dynamic library is installed: check `.linkage = .dynamic` in build.zig"
        )),
        1 => Ok(libraries.remove(0)),
        _ => Err(err!("build.zig installs several dynamic libraries")),
    };
}

fn is_library(path: &Path) -> bool {
    return path
        .extension()
        .is_some_and(|ext| ext == env::consts::DLL_EXTENSION);
}

fn build_cargo(dir: &Path) -> Result<PathBuf, Error> {
    let manifest = dir.join("Cargo.toml");

    // rustup and cargo look for `rust-toolchain.toml` and `.cargo/config.toml` from the current directory
    let output = Command::new("cargo")
        .args(["build", "--message-format=json"])
        .args(["--config", "future-incompat-report.frequency=\"never\""])
        .current_dir(dir)
        .stderr(Stdio::inherit())
        .output()
        .context("cargo")?;

    let messages: Vec<JsonValue> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| json::parse(line).ok())
        .collect();

    if !output.status.success() {
        print_errors(&messages);
        return Err(err!("cargo build: {}", output.status));
    }

    return find_library(&messages, &manifest)
        .ok_or_else(|| err!("no dynamic library is built: check `crate-type` in Cargo.toml"));
}

// cargo repeats warnings of the driver on every run, so only errors are shown
fn print_errors(messages: &[JsonValue]) {
    messages
        .iter()
        .map(|message| &message["message"])
        .filter(|message| message["level"] == "error")
        .filter_map(|message| message["rendered"].as_str())
        .for_each(|text| eprint!("{text}"));
}

fn find_library(messages: &[JsonValue], manifest: &Path) -> Option<PathBuf> {
    return messages
        .iter()
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter(|message| message["manifest_path"].as_str().map(Path::new) == Some(manifest))
        .flat_map(|message| {
            message["filenames"]
                .members()
                .filter_map(|file| file.as_str().map(PathBuf::from))
                .collect::<Vec<_>>()
        })
        .find(|file| is_library(file));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Option<Vec<ModuleConfig>>, String> {
        return parse_modules(&json::parse(text).unwrap()["modules"], Path::new("app"))
            .map_err(|error| error.to_string());
    }

    #[test]
    fn sources() {
        let modules = parse(
            r#"{ "modules": {
                "db": { "path": "../db", "driver": "mysql" },
                "legacy": { "file": "libs/legacy.so" }
            } }"#,
        );

        assert_eq!(
            modules.unwrap().unwrap(),
            [
                ModuleConfig {
                    name: "db".to_owned(),
                    source: Source::Path(PathBuf::from("app/../db")),
                    driver: Some("mysql".to_owned()),
                },
                ModuleConfig {
                    name: "legacy".to_owned(),
                    source: Source::File(PathBuf::from("app/libs/legacy.so")),
                    driver: None,
                },
            ]
        );
    }

    #[test]
    fn absent_is_not_empty() {
        assert_eq!(parse("{}"), Ok(None));
        assert_eq!(parse(r#"{ "modules": {} }"#), Ok(Some(Vec::new())));
    }

    #[test]
    fn invalid() {
        let error = |modules: &str| parse(&format!(r#"{{ "modules": {modules} }}"#)).unwrap_err();

        assert_eq!(error("[]"), "`modules`: expected an object");
        assert_eq!(error(r#"{ "a": "b" }"#), "`modules.a`: expected an object");
        assert_eq!(
            error(r#"{ "../a": {} }"#),
            "`modules.../a`: invalid module name"
        );
        assert_eq!(
            error(r#"{ "a": {} }"#),
            "`modules.a`: expected either `path` or `file`"
        );
        assert_eq!(
            error(r#"{ "a": { "path": "x", "file": "y" } }"#),
            "`modules.a`: expected either `path` or `file`"
        );
        assert_eq!(
            error(r#"{ "a": { "path": 1 } }"#),
            "`modules.a.path`: expected a string"
        );
        assert_eq!(
            error(
                r#"{ "a": { "path": "x", "driver": "mysql" }, "b": { "path": "y", "driver": "mysql" } }"#
            ),
            "`modules.b.driver`: already provided by `modules.a`"
        );
    }

    #[test]
    fn steps() {
        let list = "  install (default)   Copy artifacts\n  lint-all   Run lint\n";
        assert!(has_step(list, "install"));
        assert!(!has_step(list, "lint"));
        assert!(has_step(&format!("{list}  lint   Find leaks\n"), "lint"));
    }

    #[test]
    fn library_of_the_package() {
        let ext = env::consts::DLL_EXTENSION;
        let messages = [
            format!(
                r#"{{"reason":"compiler-artifact","manifest_path":"/dep/Cargo.toml","filenames":["/t/libdep.{ext}"]}}"#
            ),
            format!(
                r#"{{"reason":"compiler-artifact","manifest_path":"/db/Cargo.toml","filenames":["/t/libdb.rlib","/t/libdb.{ext}"]}}"#
            ),
            r#"{"reason":"build-finished","success":true}"#.to_owned(),
        ]
        .map(|line| json::parse(&line).unwrap());

        assert_eq!(
            find_library(&messages, Path::new("/db/Cargo.toml")),
            Some(PathBuf::from(format!("/t/libdb.{ext}")))
        );
        assert_eq!(find_library(&messages, Path::new("/x/Cargo.toml")), None);
    }
}
