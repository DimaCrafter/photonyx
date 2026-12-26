use crate::{
    app::{config::CONFIG, modules::load_modules},
    context::session::init_session_store,
    db::connection::{init_database_connections_store, DatabaseConnections},
};
use app::App;
use photonyx_diag::{err, log, Error};
use std::{collections::HashMap, env, path::PathBuf, process};

pub mod app;
pub(crate) mod c;
pub mod context;
pub mod db;
pub mod http;
pub mod http1;
pub mod log_c;
pub mod net;
pub mod net_c;
pub mod url;
pub mod url_c;
pub mod utils;
pub mod websocket;

pub extern crate photonyx_macro;

fn parse_modules_dir() -> Result<PathBuf, Error> {
    let mut dir = PathBuf::from("modules");
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg != "--modules" {
            return Err(err!("unknown argument {}", arg.to_string_lossy())
                .detail("Usage: photonyx [--modules <dir>]"));
        }

        dir = args
            .next()
            .map(PathBuf::from)
            .ok_or_else(|| err!("--modules: value expected"))?;
    }

    return Ok(dir);
}

pub fn main() {
    let modules_dir = match parse_modules_dir() {
        Ok(dir) => dir,
        Err(error) => {
            log::error("Start server", &error);
            process::exit(2);
        }
    };

    // It sets the log level, so running before modules
    CONFIG.load();

    let app = Box::leak(Box::new(App::new()));

    match load_modules(&mut app.modules, &modules_dir) {
        Ok(true) => {}
        Ok(false) => process::exit(-1),
        Err(error) => {
            log::error(
                "Load modules",
                &Error::from(error).context(modules_dir.display().to_string()),
            );
            process::exit(-1);
        }
    }

    log::info(&format!("Loaded modules: {}", app.modules.len()));

    // stage 1 - loading database and session store providers
    let mut db_connections = DatabaseConnections::new();
    let mut session_stores = HashMap::new();

    for module in &app.modules {
        if let Some(database) = module.provide_database() {
            let db_id = database.get_id();
            for (db_conf_name, db_conf) in CONFIG["db"].entries() {
                if !matches!(db_conf["driver"].as_str(), Some(db_conf_driver) if db_conf_driver == db_id)
                {
                    continue;
                }

                match database.connect(db_conf) {
                    Err(error) => {
                        log::error(&format!("Connect to `{db_conf_name}`"), &error);
                    }
                    Ok(conn) => {
                        db_connections.register(db_conf_name.to_owned(), conn);
                    }
                }
            }
        }

        if let Some(session_store) = module.provide_session_store() {
            session_stores.insert(session_store.get_id(), session_store);
        }
    }

    init_database_connections_store(db_connections);

    if let Some(ref session_cfg) = CONFIG.session {
        if let Some(store) = session_stores.remove(&session_cfg.store) {
            match store.new_impl(&session_cfg.store_arg) {
                Ok(store_impl) => init_session_store(store_impl),
                Err(error) => {
                    log::error(
                        &format!(
                            "Initialize session store `{}:{}`",
                            &session_cfg.store, &session_cfg.store_arg
                        ),
                        &error,
                    );
                    process::exit(-1);
                }
            }
        } else {
            log::error(
                "Initialize session store",
                &err!("`{}` is not provided by any module", &session_cfg.store),
            );
            process::exit(-1);
        }
    }

    // stage 2 - loading controllers
    for module in &app.modules {
        module.provide_models();
        module.provide_routes(&mut app.router);
        module.provide_middlewares(&mut app.router);
    }

    if !app.router.errors.is_empty() {
        for (route, error) in &app.router.errors {
            log::error(&format!("Register route `{route}`"), error);
        }
        process::exit(-1);
    }

    if !db::check::check_models(&app.modules) {
        log::error_text("Server is not started: models do not match the database and `migrations_check` is `strict`");
        process::exit(-1);
    }

    // stage 3
    for module in &app.modules {
        module.startup();
    }

    app::server::start_server(app);
}
