use crate::modules::load_modules;
use json::JsonValue;
use libloading::Library;
use photonyx_diag::{err, Context, Error};
use photonyx_models::ir::{DialectBlock, Raw};
use photonyx_sql_shared::{dialect::ProvideSqlDialectFn, SqlDialect};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};

const DIALECT_BLOCKS: [&str; 2] = ["mysql", "postgres"];

// TODO: project config instead of just DB config
pub struct DbConfig {
    pub name: String,
    pub driver: String,
    /// `db.<db>.models` of the project, default `src/models/<db>`
    pub models: PathBuf,
    /// `models` is set explicitly in the project or by `--models`
    pub models_explicit: bool,
    /// `db.<db>.migrations` of the project, default `migrations/<db>`
    pub migrations: PathBuf,
    /// `db.<db>.mysql`/`postgres` of the project
    pub dialect_defaults: Vec<DialectBlock>,
    /// The `db.<db>` branch of `config.json`
    pub raw: JsonValue,
}

pub fn read_json(path: &Path) -> Result<JsonValue, Error> {
    let raw = fs::read_to_string(path).context(path.display().to_string())?;
    return json::parse(&raw).context(path.display().to_string());
}

pub fn load_project(path: &Path) -> Result<Vec<DbConfig>, Error> {
    let root = read_json(path)?;
    let base = path.parent().unwrap_or(Path::new(""));

    let mut result = Vec::new();
    for (name, item) in root["db"].entries() {
        let path_of = |key: &str, default: String| -> Result<(PathBuf, bool), Error> {
            match &item[key] {
                JsonValue::Null => {
                    return Ok((base.join(default), false));
                }
                value => {
                    return value
                        .as_str()
                        .map(|value| (base.join(value), true))
                        .ok_or_else(|| err!("`db.{name}.{key}`: expected a string"))
                        .context(path.display().to_string());
                }
            };
        };

        let (models, models_explicit) = path_of("models", format!("src/models/{name}"))?;
        result.push(DbConfig {
            name: name.to_owned(),
            driver: item["driver"]
                .as_str()
                .ok_or_else(|| err!("`db.{name}.driver` is missing"))
                .context(path.display().to_string())?
                .to_owned(),
            models,
            models_explicit,
            migrations: path_of("migrations", format!("migrations/{name}"))?.0,
            dialect_defaults: DIALECT_BLOCKS
                .iter()
                .filter(|dialect| !item[**dialect].is_null())
                .map(|dialect| DialectBlock {
                    dialect: (*dialect).to_owned(),
                    value: raw_of(&item[*dialect]),
                })
                .collect(),
            raw: JsonValue::Null,
        });
    }

    return Ok(result);
}

/// Controllers' `path` relative to the directory of the project file
pub fn load_controllers(path: &Path) -> Result<PathBuf, Error> {
    return match &read_json(path)?["controllers"] {
        JsonValue::Null => Ok(PathBuf::from("src/controllers")),
        value => value
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| err!("`controllers`: expected a string"))
            .context(path.display().to_string()),
    };
}

pub fn attach_connections(dbs: &mut [DbConfig], path: &Path) -> Result<(), Error> {
    let root = read_json(path)?;
    for db in dbs {
        let item = &root["db"][db.name.as_str()];
        if item.is_null() {
            continue;
        }

        let driver = item["driver"]
            .as_str()
            .ok_or_else(|| err!("`db.{}.driver` is missing", db.name))
            .context(path.display().to_string())?;

        if driver != db.driver {
            return Err(err!(
                "`db.{}.driver`: \"{driver}\" differs from \"{}\" in the project file",
                db.name,
                db.driver
            ))
            .context(path.display().to_string());
        }

        let blocks = db
            .dialect_defaults
            .iter()
            .filter(|block| !item[block.dialect.as_str()].is_null());

        for block in blocks {
            let Raw::Map(defaults) = &block.value else {
                continue;
            };
            for (key, value) in defaults {
                let connection = &item[block.dialect.as_str()][key.as_str()];
                if !connection.is_null() && raw_of(connection) != *value {
                    return Err(err!(
                        "`db.{}.{}.{key}` differs from the project file",
                        db.name,
                        block.dialect
                    ))
                    .context(path.display().to_string());
                }
            }
        }

        db.raw = item.clone();
    }

    return Ok(());
}

/// Returns (Group, Models directory)[]
pub fn model_groups(dbs: &[DbConfig]) -> Result<Vec<(String, PathBuf)>, Error> {
    let mut result = Vec::new();
    for db in dbs {
        if db.models.is_dir() {
            result.push((db.name.clone(), db.models.clone()));
        } else if db.models_explicit {
            return Err(err!(
                "`db.{}.models`: directory {} not found",
                db.name,
                db.models.display()
            ));
        }
    }

    return Ok(result);
}

fn raw_of(value: &JsonValue) -> Raw {
    return match value {
        JsonValue::Null => Raw::Null,
        JsonValue::Boolean(value) => Raw::Bool(*value),
        JsonValue::Short(_) | JsonValue::String(_) => {
            Raw::Str(value.as_str().unwrap_or_default().to_owned())
        }
        JsonValue::Number(_) => match value.as_i64() {
            Some(int) if value.as_f64() == Some(int as f64) => Raw::Int(int),
            _ => Raw::Float(value.as_f64().unwrap_or_default()),
        },
        JsonValue::Array(items) => Raw::Seq(items.iter().map(raw_of).collect()),
        JsonValue::Object(object) => Raw::Map(
            object
                .iter()
                .map(|(key, item)| (key.to_owned(), raw_of(item)))
                .collect(),
        ),
    };
}

pub struct Dialects {
    items: Vec<Box<dyn SqlDialect>>,
    pub errors: Vec<String>,
}

impl Dialects {
    /// Takes drivers from `dir`, or from `modules` of the project, or from the `modules` directory
    pub fn load<'a>(
        dir: Option<&Path>,
        project: &Path,
        drivers: impl Iterator<Item = &'a str>,
    ) -> Result<Dialects, Error> {
        if let Some(dir) = dir {
            return Ok(Dialects::from_dir(dir));
        }

        let Some(modules) = load_modules(project)? else {
            return Ok(Dialects::from_dir(Path::new("modules")));
        };

        let work_dir = project.parent().unwrap_or(Path::new("")).join(".onyx");
        let mut result = Dialects::empty();
        for driver in drivers.collect::<BTreeSet<_>>() {
            let module = modules
                .iter()
                .find(|module| module.driver.as_deref() == Some(driver))
                .ok_or_else(|| err!("`modules`: no module with `\"driver\": \"{driver}\"`"))
                .context(project.display().to_string())?;

            let path = module
                .library(&work_dir)
                .with_context(|| format!("module `{}`", module.name))?;
            result
                .add_library(&path)
                .with_context(|| format!("module `{}`", module.name))?;
        }

        return Ok(result);
    }

    fn empty() -> Dialects {
        return Dialects {
            items: Vec::new(),
            errors: Vec::new(),
        };
    }

    fn from_dir(dir: &Path) -> Dialects {
        let mut result = Dialects::empty();
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                result.errors.push(format!("{}: {error}", dir.display()));
                return result;
            }
        };

        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext == env::consts::DLL_EXTENSION)
            })
            .collect();

        paths.sort();

        for path in paths {
            if let Err(error) = result.add_library(&path) {
                result.errors.push(error.to_string());
            }
        }

        return result;
    }

    fn add_library(&mut self, path: &Path) -> Result<(), Error> {
        let lib = unsafe { Library::new(path) }
            .map_err(|error| Error::new(error.to_string()))
            .context(path.display().to_string())?;

        let provide = unsafe { lib.get::<ProvideSqlDialectFn>(b"provide_sql_dialect") }
            .ok()
            .map(|symbol| *symbol);
        if let Some(provide) = provide {
            self.items.push(provide());
        }

        // The dialect's code lives in the library and will be loaded as long as CLI task run
        std::mem::forget(lib);
        // TODO? Bound `lib` to the dialect or a DB module to avoid forgetting

        return Ok(());
    }

    pub fn find(&self, driver: &str) -> Option<&dyn SqlDialect> {
        return self
            .items
            .iter()
            .find(|dialect| dialect.id() == driver)
            .map(|dialect| dialect.as_ref());
    }
}
