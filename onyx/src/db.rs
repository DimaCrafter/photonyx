use crate::{
    config::{DbConfig, Dialects},
    model_errors,
    plan::{parse_args, select_dbs, Options},
    usage_error,
};
use photonyx_diag::{err, log, Context, Error};
use photonyx_models::{emit, ir::ModelSet, load_groups};
use photonyx_sql_shared::{
    compare::{self, Drift},
    dialect::{SqlSession, SqlValue},
    import,
    migrate::{self, Status},
    migration::{self, SNAPSHOT_FILE},
    schema::{ColumnType, DbSchema},
    to_db, SqlDialect,
};

/// `action` is the headline of errors, `action_on` + the database name of errors of one database
fn each_db(
    command: &str,
    (action, action_on): (&str, &str),
    args: &[&str],
    allowed: &[&str],
    need_db: bool,
    run: impl Fn(&Options, &DbConfig, &dyn SqlDialect, &str) -> Result<bool, Error>,
) -> i32 {
    let options = match parse_args(args, allowed) {
        Ok(options) if need_db && options.db.is_none() => {
            usage_error(action, command, err!("--db is required"));
            return 2;
        }
        Ok(options) => options,
        Err(error) => {
            usage_error(action, command, error);
            return 2;
        }
    };

    let dbs = match select_dbs(&options) {
        Ok(dbs) => dbs,
        Err(error) => {
            log::error(action, &error);
            return 1;
        }
    };

    let drivers = dbs
        .iter()
        .filter(|db| !db.raw.is_null())
        .map(|db| db.driver.as_str());
    let dialects = match Dialects::load(options.modules.as_deref(), &options.project, drivers) {
        Ok(dialects) => dialects,
        Err(error) => {
            log::error("Load database drivers", &error);
            return 1;
        }
    };
    let width = dbs
        .iter()
        .map(|db| db.name.chars().count() + 2)
        .max()
        .unwrap_or(0)
        .max(10);

    let mut code = 0;
    for db in &dbs {
        let head = format!("{:<width$}", db.name);
        if db.raw.is_null() {
            println!(
                "{head}{}",
                log::warning_note(&format!(
                    "no db.{} in {}, skipped",
                    db.name,
                    options.config.display()
                ))
            );
            if options.db.is_some() {
                code = 1;
            }

            continue;
        }

        let dialect = match dialects.find(&db.driver) {
            Some(dialect) => dialect,
            None => {
                println!(
                    "{head}{}",
                    log::warning_note(&format!(
                        "driver \"{}\" has no schema dialect, skipped",
                        db.driver
                    ))
                );
                for error in &dialects.errors {
                    println!("{}{}", " ".repeat(width + 2), log::paint_dimmed(error));
                }

                if options.db.is_some() {
                    code = 1;
                }

                continue;
            }
        };

        match run(&options, db, dialect, &head) {
            Ok(true) => {}
            Ok(false) => code = 1,
            Err(error) => {
                log::error(&format!("{action_on} `{}`", db.name), &error);
                code = 1;
            }
        }
    }

    return code;
}

fn connect(db: &DbConfig, dialect: &dyn SqlDialect) -> Result<Box<dyn SqlSession>, Error> {
    return dialect.connect(&db.raw).context("connect");
}

fn read_snapshot(db: &DbConfig) -> Result<Option<ModelSet>, Error> {
    return Ok(migration::read_snapshot(&db.migrations)?.map(|(set, _)| set));
}

fn indent(head: &str) -> String {
    return " ".repeat(head.chars().count() + 2);
}

fn print_drift(drift: &Drift, head: &str) {
    let pad = indent(head);
    let lines = compare::describe(drift);
    let width = lines
        .iter()
        .map(|(table, _)| table.chars().count())
        .chain(drift.extra.iter().map(|table| table.chars().count()))
        .max()
        .unwrap_or(0)
        + 2;

    for (table, items) in &lines {
        for (i, item) in items.iter().enumerate() {
            let name = if i == 0 { table.as_str() } else { "" };
            println!("{pad}{name:<width$}{}", log::paint_warning(item));
        }
    }

    for table in &drift.extra {
        println!(
            "{pad}{}",
            log::paint_dimmed(&format!("{table:<width$}not in the models, left as is"))
        );
    }
}

pub fn run_import(args: &[&str]) -> i32 {
    // TODO: beautify commands code
    return each_db(
        "models import",
        ("Import models", "Import models from"),
        args,
        &[
            "--project",
            "--config",
            "--modules",
            "--db",
            "--models",
            "--migrations",
            "--force",
            "--enum-hints",
        ],
        true,
        |options, db, dialect, head| {
            let mut session = connect(db, dialect)?;
            let schema = dialect.introspect(session.as_mut())?;
            let draft =
                import::import(&schema, &db.name, &db.models, dialect, &db.dialect_defaults)?;

            let snapshot_path = db.migrations.join(SNAPSHOT_FILE);
            let date = chrono::Local::now().format("%Y-%m-%d");
            let header = [format!("imported from the database by `onyx models import` on {date}: review names, types and enums")];

            let mut files = Vec::<(std::path::PathBuf, String)>::new();
            for entity in &draft.group.entities {
                files.push((
                    db.models.join(format!("{}.yml", entity.name)),
                    emit::entity_to_yml(entity, &header),
                ));
            }

            let existing: Vec<String> = files
                .iter()
                .map(|(path, _)| path)
                .chain([&snapshot_path])
                .filter(|path| path.exists())
                .map(|path| path.display().to_string())
                .collect();

            if !existing.is_empty() && !options.force {
                return Err(existing.into_iter().fold(
                    err!("files exist, nothing written (--force overwrites them)"),
                    Error::detail,
                ));
            }

            migration::write_files(&files)?;

            let loaded = load_groups(&[(db.name.clone(), db.models.clone())]);
            if !loaded.errors.is_empty() {
                return Err(model_errors(&loaded.errors).context("written models"));
            }

            let (text, _) =
                migration::snapshot_text(&loaded.set, &db.name).ok_or("models group not loaded")?;
            migration::write_files(&[(snapshot_path.clone(), text)])?;

            let tables = draft
                .group
                .entities
                .iter()
                .filter(|entity| matches!(entity.kind, photonyx_models::ir::EntityKind::Table(_)))
                .count();
            println!(
                "{head}{} tables --> {}, snapshot {}",
                tables,
                db.models.display(),
                snapshot_path.display()
            );

            let pad = indent(head);
            for note in &draft.notes {
                println!("{pad}{}", log::warning_note(note));
            }

            let expected = to_db(&loaded.set, &db.name, dialect, &db.dialect_defaults)?;
            let drift = compare::drift(&schema, &expected);
            if drift.is_empty() {
                println!("{pad}round trip: models match the database");
            } else {
                println!(
                    "{pad}{}",
                    log::warning_note("round trip: the imported models differ from the database")
                );
                print_drift(&drift, head);
            }

            if options.enum_hints {
                print_enum_hints(session.as_mut(), dialect, &schema, &pad)?;
            }

            return Ok(drift.is_empty());
        },
    );
}

fn print_enum_hints(
    session: &mut dyn SqlSession,
    dialect: &dyn SqlDialect,
    schema: &DbSchema,
    pad: &str,
) -> Result<(), Error> {
    const LIMIT: usize = 20;
    for table in schema.tables.values() {
        for column in &table.columns {
            let short = matches!(column.db_type, ColumnType::Varchar(size) | ColumnType::Char(size) if size <= 64);
            let keyed = table.primary.contains(&column.name)
                || table
                    .indexes
                    .iter()
                    .any(|index| index.unique && index.columns.contains(&column.name));
            if !short || keyed {
                continue;
            }

            let ident = |name: &str| {
                name.split('.')
                    .map(|part| dialect.quote(part))
                    .collect::<Vec<_>>()
                    .join(".")
            };
            let name = dialect.quote(&column.name);
            let rows = session.query(
                &format!(
                    "SELECT DISTINCT {name} FROM {} WHERE {name} IS NOT NULL ORDER BY 1 LIMIT {}",
                    ident(&table.name),
                    LIMIT + 1
                ),
                &[],
            )?;
            if rows.is_empty() || rows.len() > LIMIT {
                continue;
            }

            let values: Vec<String> = rows
                .iter()
                .filter_map(|row| row.first().and_then(SqlValue::text))
                .map(|value| format!("'{value}'"))
                .collect();

            println!(
                "{pad}{}",
                log::paint_dimmed(&format!(
                    "{}.{}: {}",
                    table.name,
                    column.name,
                    values.join(", ")
                ))
            );
        }
    }

    return Ok(());
}

pub fn run_drift(args: &[&str]) -> i32 {
    return each_db(
        "models drift",
        ("Check drift", "Check drift of"),
        args,
        &[
            "--project",
            "--config",
            "--modules",
            "--db",
            "--models",
            "--migrations",
        ],
        false,
        |_, db, dialect, head| {
            let snapshot = match read_snapshot(db)? {
                Some(snapshot) => snapshot,
                None => {
                    println!(
                        "{head}{}",
                        log::paint_dimmed(&format!(
                            "no snapshot at {}, nothing to compare",
                            db.migrations.display()
                        ))
                    );
                    return Ok(true);
                }
            };

            let mut session = connect(db, dialect)?;
            let state = migrate::status(session.as_mut(), dialect, &db.migrations)?;
            let drift = migrate::drift_db(
                session.as_mut(),
                dialect,
                &snapshot,
                &db.name,
                &db.dialect_defaults,
            )?;

            if !state.pending.is_empty() {
                println!(
                    "{head}{}",
                    log::warning_note(&format!(
                        "{} migrations are not applied, a drift is expected (onyx migrate status)",
                        state.pending.len()
                    ))
                );
            }

            if drift.is_empty() {
                println!("{head}no drift: the database matches {SNAPSHOT_FILE}");
            } else {
                println!(
                    "{head}{}",
                    log::warning_note(&format!(
                        "drift in {} tables",
                        compare::describe(&drift).len()
                    ))
                );
            }

            print_drift(&drift, head);
            return Ok(drift.is_empty());
        },
    );
}

fn print_status(state: &Status, models_outdated: usize, head: &str) -> bool {
    let pad = indent(head);
    let last = state.applied.last();

    let summary = match last {
        Some(last) => format!(
            "{} applied, the last is {} ({})",
            state.applied.len(),
            last.name,
            last.applied_at
        ),
        None if state.initialized => "no migrations applied".to_owned(),
        None => format!(
            "no migrations applied ({} does not exist)",
            migrate::MIGRATIONS_TABLE
        ),
    };

    let clean = state.pending.is_empty() && state.changed_files.is_empty() && models_outdated == 0;
    println!("{head}{summary}{}", if clean { ", up to date" } else { "" });

    for file in &state.pending {
        let missed = if state.missed.contains(&file.name) {
            format!(
                "   {}",
                log::warning_note("older than the last applied (a branch merged later)")
            )
        } else {
            String::new()
        };
        println!("{pad}pending  {}{missed}", file.name);
    }

    for name in &state.changed_files {
        println!(
            "{pad}{}",
            log::warning_note(&format!(
                "changed  {name}: the file differs from the applied one (checksum)"
            ))
        );
    }

    for name in &state.missing_files {
        println!(
            "{pad}{}",
            log::warning_note(&format!("missing  {name}: applied, but there is no file"))
        );
    }

    if models_outdated > 0 {
        println!("{pad}{}", log::warning_note(&format!("{models_outdated} models in {} differ from {SNAPSHOT_FILE}, `onyx migrate apply` updates them", migrate::MODELS_TABLE)));
    }

    for name in &state.ignored {
        println!(
            "{pad}{}",
            log::paint_dimmed(&format!(
                "ignored  {name}: not a YYYYMMDD-NNN-<name>.sql name"
            ))
        );
    }

    return clean;
}

fn models_outdated(
    session: &mut dyn SqlSession,
    dialect: &dyn SqlDialect,
    snapshot: Option<&ModelSet>,
    group: &str,
) -> Result<usize, Error> {
    let snapshot = match snapshot {
        Some(snapshot) => snapshot,
        None => return Ok(0),
    };

    let hashes = migrate::model_hashes(snapshot, group);
    let check = migrate::check_models(session, dialect, &hashes)?;
    let mut count = check.mismatched.len() + check.unknown.len();
    if !check.no_table {
        let rows = session.query(&format!("SELECT model FROM {}", migrate::MODELS_TABLE), &[])?;
        count += rows
            .iter()
            .filter_map(|row| row.first().and_then(SqlValue::text))
            .filter(|model| !hashes.iter().any(|(name, _)| name == model))
            .count();
    }

    return Ok(count);
}

pub fn run_status(args: &[&str]) -> i32 {
    return each_db(
        "migrate status",
        ("Read migration status", "Read migration status of"),
        args,
        &[
            "--project",
            "--config",
            "--modules",
            "--db",
            "--models",
            "--migrations",
        ],
        false,
        |_, db, dialect, head| {
            let mut session = connect(db, dialect)?;
            let state = migrate::status(session.as_mut(), dialect, &db.migrations)?;
            let snapshot = read_snapshot(db)?;
            let outdated = if state.initialized {
                models_outdated(session.as_mut(), dialect, snapshot.as_ref(), &db.name)?
            } else {
                0
            };
            return Ok(print_status(&state, outdated, head));
        },
    );
}

pub fn run_apply(args: &[&str]) -> i32 {
    return each_db(
        "migrate apply",
        ("Apply migrations", "Apply migrations to"),
        args,
        &[
            "--project",
            "--config",
            "--modules",
            "--db",
            "--models",
            "--migrations",
        ],
        false,
        |_, db, dialect, head| {
            let pad = indent(head);
            let snapshot = read_snapshot(db)?;
            let mut session = connect(db, dialect)?;

            let report = migrate::apply(
                session.as_mut(),
                dialect,
                &db.migrations,
                snapshot.as_ref().map(|set| (set, db.name.as_str())),
                &db.dialect_defaults,
            )?;
            match (report.applied.len(), &report.failure) {
                (0, None) => println!("{head}nothing to apply"),
                (count, None) => println!("{head}applied {count} migrations"),
                (count, Some(failure)) => println!(
                    "{head}{}",
                    log::paint_warning(&format!(
                        "applied {count} migrations, {} failed",
                        failure.file
                    ))
                ),
            }

            for (name, statements) in &report.applied {
                let missed = if report.missed.contains(name) {
                    format!(
                        "   {}",
                        log::warning_note("older than the last applied (a branch merged later)")
                    )
                } else {
                    String::new()
                };
                println!(
                    "{pad}{name}  {}{missed}",
                    log::paint_dimmed(&format!("{statements} statements"))
                );
            }

            if let Some(failure) = &report.failure {
                let state = if failure.rolled_back {
                    "the file was rolled back".to_owned()
                } else if failure.executed > 0 {
                    format!("{} statements before it are executed and stay (DDL is not transactional), the file is not marked applied: make it start from the failed statement (or undo them by hand) and run apply again", failure.executed)
                } else {
                    "nothing of the file is executed, it is not marked applied".to_owned()
                };

                let error = failure
                    .error
                    .clone()
                    .context(format!("statement {}", failure.statement))
                    .context(format!(
                        "{}:{}",
                        db.migrations.join(&failure.file).display(),
                        failure.line
                    ))
                    .detail("");

                return Err(failure
                    .sql
                    .lines()
                    .fold(error, Error::detail)
                    .detail("")
                    .detail(state));
            }

            let snapshot = match snapshot {
                Some(snapshot) => snapshot,
                None => {
                    println!(
                        "{pad}{}",
                        log::warning_note(&format!(
                            "no {SNAPSHOT_FILE}: {} not written, no drift check",
                            migrate::MODELS_TABLE
                        ))
                    );
                    return Ok(true);
                }
            };

            let drift = migrate::drift_db(
                session.as_mut(),
                dialect,
                &snapshot,
                &db.name,
                &db.dialect_defaults,
            )?;
            if drift.is_empty() {
                println!("{pad}drift check: the database matches {SNAPSHOT_FILE}");
                print_drift(&drift, head);
                return Ok(true);
            }

            println!("{pad}{}", log::warning_note(&format!("drift check: the database does not match {SNAPSHOT_FILE}; fix forward with a new migration")));
            print_drift(&drift, head);
            return Ok(false);
        },
    );
}

pub fn run_baseline(args: &[&str]) -> i32 {
    return each_db(
        "migrate baseline",
        ("Mark baseline", "Mark baseline of"),
        args,
        &[
            "--project",
            "--config",
            "--modules",
            "--db",
            "--models",
            "--migrations",
            "--force",
        ],
        true,
        |options, db, dialect, head| {
            let pad = indent(head);
            let snapshot = read_snapshot(db)?.ok_or_else(|| err!("no {SNAPSHOT_FILE} in {}: run `onyx models import` or `onyx models snapshot` first", db.migrations.display()))?;
            let mut session = connect(db, dialect)?;

            let applied = migrate::read_applied(session.as_mut(), dialect)?.unwrap_or_default();
            if let Some(first) = applied.first() {
                return Err(err!("{} migrations are already applied (the first is {}): baseline is done once, on a database without migrations", applied.len(), first.name));
            }

            let (files, _) = migrate::list_files(&db.migrations)?;
            let others: Vec<&str> = files
                .iter()
                .map(|file| file.name.as_str())
                .filter(|name| *name != migrate::BASELINE_FILE)
                .collect();
            if !others.is_empty() {
                return Err(err!(
                    "{} already has migrations ({}): baseline goes before all of them",
                    db.migrations.display(),
                    others.join(", ")
                ));
            }

            let path = db.migrations.join(migrate::BASELINE_FILE);
            if !path.exists() {
                let ops =
                    migrate::baseline_ops(&snapshot, &db.name, dialect, &db.dialect_defaults)?;
                let statements = dialect.render(&ops);
                let changes = migration::summarize(&ops);
                let date = chrono::Local::now().format("%Y-%m-%d");

                let mut header = vec![
				format!("Baseline of `{}`: the whole schema of {SNAPSHOT_FILE}, `onyx migrate baseline` on {date}.", db.name),
				"A database that already has this schema gets it marked applied without running;".to_owned(),
				"a new environment (an empty database) gets the schema from it by `onyx migrate apply`.".to_owned(),
				String::new()
			];
                let width = changes
                    .iter()
                    .map(|change| change.table.chars().count())
                    .max()
                    .unwrap_or(0)
                    + 2;
                header.extend(
                    changes
                        .iter()
                        .map(|change| format!("{:<width$}{}", change.table, change.describe())),
                );

                let text = migration::compose(&header, &statements, ops.len());
                migration::write_files(&[(path.clone(), text.text)])?;
                println!("{head}{} written", path.display());
            } else {
                println!("{head}{} exists, using it", path.display());
            }

            let schema = dialect.introspect(session.as_mut())?;
            if schema.tables.is_empty() {
                println!("{pad}the database is empty: run `onyx migrate apply` to create the schema from the baseline");
                return Ok(true);
            }

            let drift = migrate::drift_db(
                session.as_mut(),
                dialect,
                &snapshot,
                &db.name,
                &db.dialect_defaults,
            )?;
            if !drift.is_empty() {
                println!(
                    "{pad}{}",
                    log::warning_note(&format!("the database differs from {SNAPSHOT_FILE}:"))
                );
                print_drift(&drift, head);
                if !options.force {
                    return Err(err!("baseline must describe the database as it is: fix the models (or re-import them) and run `onyx models snapshot`, or pass --force to mark it anyway"));
                }
            }

            let (files, _) = migrate::list_files(&db.migrations)?;
            let file = files
                .iter()
                .find(|file| file.name == migrate::BASELINE_FILE)
                .ok_or("baseline file disappeared")?;
            migrate::mark_baseline(
                session.as_mut(),
                dialect,
                file,
                &snapshot,
                &db.name,
                &db.dialect_defaults,
            )?;
            println!(
                "{pad}marked applied without running; {} written",
                migrate::MODELS_TABLE
            );
            return Ok(true);
        },
    );
}
