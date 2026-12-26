use crate::{config, generate::PROTOCOL, usage_error};
use json::JsonValue;
use photonyx_diag::{err, log, Context, Error};
use std::{
    collections::HashMap,
    fs,
    io::IsTerminal,
    path::{Path, PathBuf},
};

mod zig;

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
const PROVIDER: [&str; 2] = ["provide", "routes"];
const OUTPUT: &str = "routes.gen.zig";

struct Options {
    project: PathBuf,
    decls: PathBuf,
}

struct SourceFile {
    /// Relative to the controllers directory, separated by `/`
    path: String,
    valid: bool,
    functions: Vec<Function>,
}

struct Function {
    name: String,
    line: usize,
    /// Takes only the request and returns nothing
    handler: bool,
}

struct Route {
    method: &'static str,
    path: String,
    file: String,
    function: String,
}

struct Provider {
    file: String,
    function: String,
}

#[derive(Default)]
struct Analysis {
    /// Grouped by file
    routes: Vec<Route>,
    /// Functions that register routes themselves
    providers: Vec<Provider>,
    /// Files with syntax errors
    broken: Vec<String>,
    errors: Vec<String>,
}

fn parse_args(args: &[&str]) -> Result<Options, Error> {
    let mut lang = None;
    let mut project = PathBuf::from("photonyx.json");
    let mut positional = Vec::new();

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = || iter.next().ok_or_else(|| err!("{arg}: value expected"));
        match *arg {
            "--lang" => lang = Some(*value()?),
            "--project" => project = PathBuf::from(*value()?),
            "--protocol" => {
                let protocol = *value()?;
                if protocol != PROTOCOL {
                    return Err(err!(
                        "the build helper uses protocol {protocol}, this onyx supports {PROTOCOL}"
                    ));
                }
            }
            _ if arg.starts_with("--") => return Err(err!("unknown option {arg}")),
            _ => positional.push(*arg),
        }
    }

    let lang = lang.ok_or("--lang is required (zig)")?;
    if lang != "zig" {
        return Err(err!("unsupported language `{lang}`, only zig is available"));
    }

    return match positional.as_slice() {
        [decls] => Ok(Options {
            project,
            decls: PathBuf::from(decls),
        }),
        _ => Err(err!("expected <decls.json>")),
    };
}

pub fn run(args: &[&str]) -> i32 {
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(error) => {
            usage_error("Generate routes", "routes generate", error);
            return 2;
        }
    };

    if let Err(error) = generate(&options) {
        log::error("Generate routes", &error);
        return 1;
    }

    return 0;
}

fn generate(options: &Options) -> Result<(), Error> {
    let controllers = config::load_controllers(&options.project)?;
    let base = options.project.parent().unwrap_or(Path::new(""));

    let import_dir = controllers
        .file_name()
        .ok_or_else(|| err!("`controllers`: expected a directory, like `src/controllers`"))?
        .to_string_lossy();
    let title = controllers.to_string_lossy().replace('\\', "/");

    let analysis = analyze(&read_decls(&options.decls)?, &title);

    // The build tool shows them as compile errors
    if std::io::stderr().is_terminal() {
        for error in &analysis.errors {
            log::error("Generate routes", &Error::new(error));
        }
    }

    let output = base.join(controllers.with_file_name(OUTPUT));
    let content = zig::render(&analysis, &title, &import_dir);

    // An extra write would wake up `zig build --watch` and ZLS
    if fs::read(&output).is_ok_and(|existing| existing == content.as_bytes()) {
        return Ok(());
    }

    return fs::write(&output, content).context(output.display().to_string());
}

fn read_decls(path: &Path) -> Result<Vec<SourceFile>, Error> {
    let raw = fs::read_to_string(path).context(path.display().to_string())?;
    let root = json::parse(&raw).context(path.display().to_string())?;

    let text = |value: &JsonValue| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| err!("{}: unexpected format", path.display()))
    };

    let mut files = Vec::new();
    for file in root["files"].members() {
        let mut functions = Vec::new();
        for function in file["functions"].members() {
            functions.push(Function {
                name: text(&function["name"])?,
                line: function["line"].as_usize().unwrap_or(0),
                handler: function["handler"].as_bool().unwrap_or(true),
            });
        }

        files.push(SourceFile {
            path: text(&file["path"])?,
            valid: file["valid"].as_bool().unwrap_or(false),
            functions,
        });
    }

    return Ok(files);
}

fn analyze(files: &[SourceFile], controllers: &str) -> Analysis {
    let mut result = Analysis::default();
    let mut places: HashMap<(&str, String), String> = HashMap::new();

    for file in files {
        if !file.valid {
            result.broken.push(file.path.clone());
            continue;
        }

        let mut handlers = Vec::new();
        for function in &file.functions {
            let name = &function.name;
            let place = format!("{controllers}/{}:{}", file.path, function.line);

            if split_words(name) == PROVIDER {
                result.providers.push(Provider {
                    file: file.path.clone(),
                    function: name.clone(),
                });
                continue;
            }

            match split_function(name) {
                Ok((method, words)) => handlers.push((name, place, method, words)),
                Err(message) if function.handler => {
                    result.errors.push(format!("{place}: `{name}`: {message}"));
                }
                // A helper for other files
                Err(_) => {}
            }
        }

        if handlers.is_empty() {
            continue;
        }

        let prefix = match file_prefix(&file.path) {
            Ok(prefix) => prefix,
            Err(message) => {
                let error = format!("{controllers}/{}: {message}", file.path);
                result.errors.push(error);
                continue;
            }
        };

        for (function, place, method, name) in handlers {
            if prefix == "/" && !name.is_empty() {
                result.errors.push(format!(
                    "{place}: `{function}`: `{}` handles only `/`, move the function to `{}` as `{method}`",
                    file.path,
                    file.path.replacen("index", &name, 1)
                ));
                continue;
            }

            let path = if name.is_empty() {
                prefix.clone()
            } else {
                format!("{prefix}/{name}")
            };

            if let Some(existing) = places.get(&(method, path_shape(&path))) {
                result.errors.push(format!(
                    "{place}: `{function}`: route {} {path} is already defined at {existing}",
                    method.to_uppercase()
                ));
                continue;
            }

            places.insert((method, path_shape(&path)), place);
            result.routes.push(Route {
                method,
                path,
                file: file.path.clone(),
                function: function.clone(),
            });
        }
    }

    return result;
}

/// `module/{id}.zig` -> `/module/{id}`, `index.zig` -> `/`
fn file_prefix(path: &str) -> Result<String, String> {
    let path = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    if path == "index" {
        return Ok("/".to_owned());
    }

    let mut params = Vec::new();

    for part in path.split('/') {
        let param = part
            .strip_prefix('{')
            .and_then(|part| part.strip_suffix('}'));

        let name = param.unwrap_or(part);
        let allowed = |ch: char| ch.is_ascii_alphanumeric() || "-_.~".contains(ch);
        if name.is_empty() || !name.chars().all(allowed) {
            return Err(format!(
                "`{part}` can not be a path segment: use letters, digits, `-`, `_`, `.`, `~` or a parameter like `{{id}}`"
            ));
        }

        if let Some(name) = param {
            if params.contains(&name) {
                return Err(format!("parameter `{name}` is used twice"));
            }
            params.push(name);
        }
    }

    return Ok(format!("/{path}"));
}

/// `postSubThing` -> `("post", "sub-thing")`
fn split_function(function: &str) -> Result<(&'static str, String), String> {
    if !function
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return Err("use only latin letters, digits and `_`".to_owned());
    }

    let words = split_words(function);
    let method = words
        .first()
        .and_then(|word| METHODS.into_iter().find(|method| method == word));

    return match method {
        Some(method) => Ok((method, words[1..].join("-"))),
        None => Err(format!(
            "a request handler must start with an HTTP method ({}), like `getStatus`; if it is not a route, make it private or put it in a struct",
            METHODS.join(", ")
        )),
    };
}

/// Splits both `camelCase` and `snake_case`, so every language gets the same paths
fn split_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();

    for part in name.split('_').filter(|part| !part.is_empty()) {
        let chars: Vec<char> = part.chars().collect();
        let mut word = String::new();

        for (i, ch) in chars.iter().enumerate() {
            let starts_word = ch.is_ascii_uppercase()
                && i != 0
                && (!chars[i - 1].is_ascii_uppercase()
                    || chars.get(i + 1).is_some_and(char::is_ascii_lowercase));

            if starts_word {
                words.push(std::mem::take(&mut word));
            }
            word.push(ch.to_ascii_lowercase());
        }

        words.push(word);
    }

    return words;
}

/// The router does not distinguish parameters by name
fn path_shape(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .map(|part| if part.starts_with('{') { "{}" } else { part })
        .collect();
    return parts.join("/");
}

#[cfg(test)]
mod tests {
    use super::{analyze, split_words, zig, Analysis, Function, SourceFile};

    /// Names of helpers start with `~`
    fn check(files: &[(&str, &[&str])]) -> Analysis {
        let files: Vec<SourceFile> = files
            .iter()
            .map(|(path, functions)| SourceFile {
                path: path.to_string(),
                valid: true,
                functions: functions
                    .iter()
                    .enumerate()
                    .map(|(i, name)| Function {
                        name: name.trim_start_matches('~').to_owned(),
                        line: i + 1,
                        handler: !name.starts_with('~'),
                    })
                    .collect(),
            })
            .collect();
        return analyze(&files, "src/controllers");
    }

    fn routes(analysis: &Analysis) -> Vec<String> {
        return analysis
            .routes
            .iter()
            .map(|route| format!("{} {}", route.method, route.path))
            .collect();
    }

    #[test]
    fn names_to_routes() {
        let analysis = check(&[
            ("auth.zig", &["postLogin", "getSession", "deleteSession"]),
            (
                "module/{id}.zig",
                &["get", "delete", "getSubThing", "post_sub_thing"],
            ),
        ]);

        assert!(analysis.errors.is_empty());
        assert_eq!(
            routes(&analysis),
            [
                "post /auth/login",
                "get /auth/session",
                "delete /auth/session",
                "get /module/{id}",
                "delete /module/{id}",
                "get /module/{id}/sub-thing",
                "post /module/{id}/sub-thing",
            ]
        );
    }

    #[test]
    fn words() {
        assert_eq!(split_words("getHTTPStatus"), ["get", "http", "status"]);
        assert_eq!(split_words("getV2Users"), ["get", "v2", "users"]);
        assert_eq!(split_words("get_v2_users"), ["get", "v2", "users"]);
        assert_eq!(split_words("getaway"), ["getaway"]);
    }

    #[test]
    fn invalid_names() {
        let analysis = check(&[
            ("a.zig", &["logout", "getaway", "get-x", "getOk"]),
            ("file-{id}.zig", &["get"]),
            ("{id}/{id}.zig", &["get"]),
            ("имя.zig", &["get"]),
        ]);

        assert_eq!(routes(&analysis), ["get /a/ok"]);
        assert_eq!(analysis.errors.len(), 6);
        assert!(analysis.errors[0].starts_with("src/controllers/a.zig:1: `logout`: "));
    }

    #[test]
    fn root_index() {
        let analysis = check(&[
            ("index.zig", &["get", "post", "getHealthCheck"]),
            ("item/index.zig", &["get", "getAll"]),
        ]);

        assert_eq!(
            routes(&analysis),
            ["get /", "post /", "get /item/index", "get /item/index/all"]
        );
        assert_eq!(
            analysis.errors,
            ["src/controllers/index.zig:3: `getHealthCheck`: `index.zig` handles only `/`, move the function to `health-check.zig` as `get`"]
        );
    }

    #[test]
    fn helpers() {
        let analysis = check(&[
            ("item.zig", &["get", "~render", "logout"]),
            ("shared helpers.zig", &["~notFound"]),
        ]);

        assert_eq!(routes(&analysis), ["get /item"]);
        assert_eq!(analysis.errors.len(), 1);
        assert!(analysis.errors[0].starts_with("src/controllers/item.zig:3: `logout`: "));
    }

    #[test]
    fn providers() {
        let analysis = check(&[
            ("files.zig", &["~provideRoutes"]),
            ("index.zig", &["get", "~provideRoutes"]),
        ]);

        assert!(analysis.errors.is_empty());
        assert_eq!(
            zig::render(&analysis, "src/controllers", "controllers"),
            r#"//! Generated by onyx from src/controllers, do not edit

const p = @import("photonyx");
const c0 = @import("controllers/index.zig");
const c1 = @import("controllers/files.zig");

pub fn register(router: *p.Router) void {
    router.get("/", c0.get);
    c1.provideRoutes(router);
    c0.provideRoutes(router);
}
"#
        );
    }

    #[test]
    fn conflicts() {
        let analysis = check(&[
            ("auth.zig", &["getSession"]),
            ("auth/session.zig", &["get", "delete"]),
            ("item/{id}.zig", &["get"]),
            ("item/{name}.zig", &["get"]),
        ]);

        assert_eq!(
            analysis.errors,
            [
                "src/controllers/auth/session.zig:1: `get`: route GET /auth/session is already defined at src/controllers/auth.zig:1",
                "src/controllers/item/{name}.zig:1: `get`: route GET /item/{name} is already defined at src/controllers/item/{id}.zig:1",
            ]
        );
    }

    #[test]
    fn rendered_zig() {
        let mut analysis = check(&[("auth.zig", &["postLogin"]), ("{id}.zig", &["get"])]);
        assert_eq!(
            zig::render(&analysis, "src/controllers", "controllers"),
            r#"//! Generated by onyx from src/controllers, do not edit

const p = @import("photonyx");
const c0 = @import("controllers/auth.zig");
const c1 = @import("controllers/{id}.zig");

pub fn register(router: *p.Router) void {
    router.post("/auth/login", c0.postLogin);
    router.get("/{id}", c1.get);
}
"#
        );

        analysis.routes.clear();
        analysis.errors.push("a \"b\"".to_owned());
        let code = zig::render(&analysis, "src/controllers", "controllers");
        assert!(code.contains(r#"@compileError("a \"b\"");"#));
        assert!(code.contains("_ = router;"));
    }
}
