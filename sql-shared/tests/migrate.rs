//! The same against real MySQL and MariaDB is in photonyx-mysql (`db_tests.rs`).

use common::*;
use photonyx_diag::{err, Error};
use photonyx_models::{emit, ir::*, parse::parse_entity, snapshot, to_runtime};
use photonyx_sql_shared::{
    compare::drift,
    dialect::{Row, SqlSession, SqlValue},
    import::{import, model_name},
    migrate::{self, MIGRATIONS_TABLE, MODELS_TABLE},
    schema::*,
    to_db,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

mod common;

#[derive(Default)]
struct FakeSession {
    tables: BTreeSet<String>,
    migrations: Vec<(String, String)>,
    models: BTreeMap<String, String>,
    executed: Vec<String>,
}

fn text(value: &SqlValue) -> String {
    return value.text().unwrap_or_default();
}

impl SqlSession for FakeSession {
    fn query(&mut self, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, Error> {
        let str_row = |values: &[&str]| {
            values
                .iter()
                .map(|value| SqlValue::Str(value.to_string()))
                .collect::<Row>()
        };

        if sql == "TABLE EXISTS ?" {
            return Ok(if self.tables.contains(&text(&params[0])) {
                vec![Vec::new()]
            } else {
                Vec::new()
            });
        }

        if sql.starts_with(&format!(
            "SELECT name, checksum, applied_at FROM {MIGRATIONS_TABLE}"
        )) {
            return Ok(self
                .migrations
                .iter()
                .map(|(name, checksum)| str_row(&[name, checksum, "2026-10-24 00:00:00"]))
                .collect());
        }

        if sql.starts_with(&format!("INSERT INTO {MIGRATIONS_TABLE}")) {
            self.migrations.push((text(&params[0]), text(&params[1])));
            return Ok(Vec::new());
        }

        if sql.starts_with(&format!("SELECT model, hash FROM {MODELS_TABLE}")) {
            return Ok(self
                .models
                .iter()
                .map(|(model, hash)| str_row(&[model, hash]))
                .collect());
        }

        if sql.starts_with(&format!("INSERT INTO {MODELS_TABLE}"))
            || sql.starts_with(&format!("UPDATE {MODELS_TABLE}"))
        {
            self.models.insert(text(&params[1]), text(&params[0]));
            return Ok(Vec::new());
        }

        if sql.starts_with(&format!("DELETE FROM {MODELS_TABLE}")) {
            self.models.remove(&text(&params[0]));
            return Ok(Vec::new());
        }

        return Err(err!("unexpected query: {sql}"));
    }

    fn exec(&mut self, sql: &str) -> Result<(), Error> {
        if let Some(rest) = sql.strip_prefix("create ") {
            self.tables
                .insert(rest.split(' ').next().unwrap().to_owned());
            return Ok(());
        }

        if sql.contains("FAIL") {
            return Err(err!("syntax error"));
        }

        self.executed.push(sql.to_owned());
        return Ok(());
    }
}

static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "photonyx-migrate-test-{}-{}",
        std::process::id(),
        DIR_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for (name, content) in files {
        fs::write(dir.join(name), content).unwrap();
    }

    return dir;
}

const USER: &str = "kind: table\ntable: users\nfields:\n  id: { type: u32, auto: true }\n  group: { type: string(32), enum: Group, default: user }\nindexes:\n  primary: [id]\n";
const GROUP: &str = "kind: enum\nvalues:\n  user: Клиент\n  admin: { doc: Полный доступ }\n";

#[test]
fn migration_names_and_order() {
    assert!(migrate::is_migration_name(
        "20261024-001-users-add-nick.sql"
    ));
    assert!(migrate::is_migration_name("20261024-001.sql"));
    assert!(migrate::is_migration_name(migrate::BASELINE_FILE));
    assert!(!migrate::is_migration_name("20261024-1-x.sql"));
    assert!(!migrate::is_migration_name("seed.sql"));
    assert!(!migrate::is_migration_name("20261024-001-x.sql.bak"));

    let dir = temp_dir(&[
        ("20261024-001-b-branch.sql", "SELECT 1;"),
        ("20261024-002-next.sql", "SELECT 2;"),
        ("20261024-001-a-branch.sql", "SELECT 3;"),
        ("20261023-005-yesterday.sql", "SELECT 4;"),
        (migrate::BASELINE_FILE, "SELECT 5;"),
        ("notes.sql", "SELECT 6;"),
        ("README.md", ""),
    ]);

    let (files, ignored) = migrate::list_files(&dir).unwrap();
    let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
    assert_eq!(
        names,
        [
            migrate::BASELINE_FILE,
            "20261023-005-yesterday.sql",
            "20261024-001-a-branch.sql",
            "20261024-001-b-branch.sql",
            "20261024-002-next.sql"
        ]
    );
    assert_eq!(ignored, ["notes.sql"]);
    assert_eq!(files[0].checksum, migrate::checksum("SELECT 5;"));
    assert_eq!(files[0].checksum.len(), 64);
}

#[test]
fn apply_runs_pending_in_order() {
    let set = models(&[("User", USER), ("Group", GROUP)]);
    let dir = temp_dir(&[
        ("20261024-001-b.sql", "-- b\nB1;\nB2;\n"),
        ("20261024-001-a.sql", "A1;\n"),
    ]);

    let mut session = FakeSession::default();
    let report =
        migrate::apply(&mut session, &TestDialect, &dir, Some((&set, "main")), &[]).unwrap();
    assert!(report.failure.is_none());
    assert!(report.missed.is_empty());
    assert_eq!(
        report.applied,
        [
            ("20261024-001-a.sql".to_owned(), 1),
            ("20261024-001-b.sql".to_owned(), 2)
        ]
    );
    assert_eq!(session.executed, ["A1", "B1", "B2"]);
    assert!(session.tables.contains(MIGRATIONS_TABLE) && session.tables.contains(MODELS_TABLE));
    assert_eq!(session.models.keys().collect::<Vec<_>>(), ["User"]);
    assert_eq!(
        session.models["User"],
        migrate::model_hashes(&set, "main")[0].1
    );

    let report =
        migrate::apply(&mut session, &TestDialect, &dir, Some((&set, "main")), &[]).unwrap();
    assert!(report.applied.is_empty());
    assert_eq!(session.executed.len(), 3);

    // a branch merged later with an older file: applied with a warning
    fs::write(dir.join("20261023-001-old-branch.sql"), "OLD;").unwrap();
    fs::write(dir.join("20261025-001-next.sql"), "NEXT;").unwrap();
    let state = migrate::status(&mut session, &TestDialect, &dir).unwrap();
    assert_eq!(
        state
            .pending
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>(),
        ["20261023-001-old-branch.sql", "20261025-001-next.sql"]
    );
    assert_eq!(state.missed, ["20261023-001-old-branch.sql"]);

    let report = migrate::apply(&mut session, &TestDialect, &dir, None, &[]).unwrap();
    assert_eq!(report.missed, ["20261023-001-old-branch.sql"]);
    assert_eq!(session.executed[3..], ["OLD", "NEXT"]);
    assert!(!report.models_written);

    fs::write(dir.join("20261024-001-a.sql"), "A1;\nA2;\n").unwrap();
    fs::write(dir.join("20261026-001-later.sql"), "LATER;").unwrap();
    let error = migrate::apply(&mut session, &TestDialect, &dir, None, &[]).unwrap_err();
    assert!(error.to_string().contains("20261024-001-a.sql"), "{error}");
    assert_eq!(session.executed.len(), 5);

    let state = migrate::status(&mut session, &TestDialect, &dir).unwrap();
    assert_eq!(state.changed_files, ["20261024-001-a.sql"]);

    fs::remove_file(dir.join("20261025-001-next.sql")).unwrap();
    let state = migrate::status(&mut session, &TestDialect, &dir).unwrap();
    assert_eq!(state.missing_files, ["20261025-001-next.sql"]);
}

#[test]
fn apply_stops_on_the_failed_statement() {
    let dir = temp_dir(&[
        (
            "20261024-001-first.sql",
            "ONE;\nTWO;\n\nFAIL HERE;\nTHREE;\n",
        ),
        ("20261024-002-second.sql", "FOUR;"),
    ]);

    let mut session = FakeSession::default();
    let report = migrate::apply(&mut session, &TestDialect, &dir, None, &[]).unwrap();
    let failure = report.failure.unwrap();
    assert_eq!(
        (
            failure.file.as_str(),
            failure.statement,
            failure.line,
            failure.executed
        ),
        ("20261024-001-first.sql", 3, 4, 2)
    );
    assert_eq!(failure.sql, "FAIL HERE");
    assert!(!failure.rolled_back);
    assert_eq!(session.executed, ["ONE", "TWO"]);
    assert!(session.migrations.is_empty());
}

#[test]
fn models_rows_follow_the_snapshot() {
    let before = models(&[
        ("User", USER),
        ("Group", GROUP),
        ("Tag", "kind: table\ntable: tags\nfields:\n  id: u32\n"),
    ]);
    let after = models(&[
        (
            "User",
            &USER
                .replace("default: user", "default: admin")
                .replace("  group:", "  nick: ?string(32)\n  group:"),
        ),
        ("Group", GROUP),
    ]);

    let mut session = FakeSession::default();
    session.tables.insert(MODELS_TABLE.to_owned());
    migrate::write_models(&mut session, &migrate::model_hashes(&before, "main")).unwrap();
    assert_eq!(session.models.keys().collect::<Vec<_>>(), ["Tag", "User"]);

    let old_user = session.models["User"].clone();
    let hashes = migrate::model_hashes(&after, "main");
    migrate::write_models(&mut session, &hashes).unwrap();
    assert_eq!(session.models.keys().collect::<Vec<_>>(), ["User"]);
    assert_ne!(session.models["User"], old_user);

    let mut check_input = hashes.clone();
    check_input.push(("Tag".to_owned(), "x".to_owned()));
    let result = migrate::check_models(&mut session, &TestDialect, &check_input).unwrap();
    assert!(result.mismatched.is_empty() && !result.no_table);
    assert_eq!(result.unknown, ["Tag"]);

    let result =
        migrate::check_models(&mut session, &TestDialect, &[("User".to_owned(), old_user)])
            .unwrap();
    assert_eq!(result.mismatched, ["User"]);

    let mut empty = FakeSession::default();
    let result = migrate::check_models(&mut empty, &TestDialect, &hashes).unwrap();
    assert!(result.no_table);
    assert_eq!(result.unknown, ["User"]);
}

#[test]
fn snapshot_hashes_equal_module_hashes() {
    // the core hashes the runtime JSON of a module built from yml; apply - from the snapshot
    let set = models(&[("User", USER), ("Group", GROUP)]);
    let module = to_runtime(&set);

    let root = snapshot::to_json(&set, "main").unwrap();
    let (restored, _) =
        snapshot::from_json(&json::parse(&snapshot::pretty(&root)).unwrap()).unwrap();
    let hashes = migrate::model_hashes(&restored, "main");
    assert_eq!(
        hashes,
        [(
            "User".to_owned(),
            module.hash_model("main", "User").unwrap()
        )]
    );

    let documented = models(&[
        ("User", USER),
        ("Group", &GROUP.replace("Клиент", "Customer")),
    ]);
    assert_eq!(migrate::model_hashes(&documented, "main"), hashes);
    let extended = models(&[
        ("User", USER),
        ("Group", &format!("{GROUP}  support: Поддержка\n")),
    ]);
    assert_ne!(migrate::model_hashes(&extended, "main"), hashes);
}

#[test]
fn baseline_is_marked_once() {
    let set = models(&[("User", USER), ("Group", GROUP)]);
    let ops = migrate::baseline_ops(&set, "main", &TestDialect, &[]).unwrap();
    assert_eq!(
        ops.iter().map(describe).collect::<Vec<_>>(),
        ["create users []"]
    );

    let dir = temp_dir(&[(migrate::BASELINE_FILE, "CREATE users;")]);
    let (files, _) = migrate::list_files(&dir).unwrap();

    let mut session = FakeSession::default();
    migrate::mark_baseline(&mut session, &TestDialect, &files[0], &set, "main", &[]).unwrap();
    assert!(session.executed.is_empty());
    assert_eq!(
        session.migrations,
        [(migrate::BASELINE_FILE.to_owned(), files[0].checksum.clone())]
    );
    assert_eq!(session.models.len(), 1);

    let state = migrate::status(&mut session, &TestDialect, &dir).unwrap();
    assert!(state.pending.is_empty() && state.changed_files.is_empty());

    let error = migrate::mark_baseline(&mut session, &TestDialect, &files[0], &set, "main", &[])
        .unwrap_err();
    assert!(
        error.to_string().contains("baseline is done once"),
        "{error}"
    );
}

fn column(
    name: &str,
    ty: ColumnType,
    nullable: bool,
    default: Option<DefaultValue>,
) -> ColumnSchema {
    return ColumnSchema {
        default,
        ..ColumnSchema::new(name, ty, nullable)
    };
}

fn mysql_block(entries: &[(&str, &str)]) -> DialectBlock {
    return DialectBlock {
        dialect: "mysql".to_owned(),
        value: Raw::Map(
            entries
                .iter()
                .map(|(key, value)| (key.to_string(), Raw::Str(value.to_string())))
                .collect(),
        ),
    };
}

#[test]
fn drift_ignores_what_the_database_reports_its_own_way() {
    let set = models(&[
		("User", "kind: table\ntable: users\nfields:\n  id: { type: u32, auto: true }\n  ratio: { type: f32, default: 2 }\n  flag: { type: bool, default: false }\n  name: { type: string(32), mysql: { collation: utf8mb4_general_ci } }\nindexes:\n  primary: [id]\n  name: { columns: [name], mysql: { using: btree } }\n  parent: { columns: [id], link: User, delete: none }\n"),
	]);
    let defaults = [mysql_block(&[
        ("charset", "utf8mb4"),
        ("collation", "utf8mb4_general_ci"),
        ("engine", "innodb"),
    ])];
    let expected = to_db(&set, "main", &TestDialect, &defaults).unwrap();

    let mut table = TableSchema::new("users");
    table.columns = vec![
        ColumnSchema {
            auto_increment: true,
            ..column(
                "id",
                ColumnType::Int {
                    size: IntSize::Normal,
                    unsigned: true,
                },
                false,
                None,
            )
        },
        column(
            "ratio",
            ColumnType::Float,
            false,
            Some(DefaultValue::Float(2.0)),
        ),
        column("flag", ColumnType::Bool, false, Some(DefaultValue::Int(0))),
        column("name", ColumnType::Varchar(32), false, None),
    ];
    table.primary = vec!["id".to_owned()];
    table.indexes = vec![
        IndexSchema {
            name: "name".to_owned(),
            columns: vec!["name".to_owned()],
            unique: false,
            using: None,
        },
        IndexSchema {
            name: "parent".to_owned(),
            columns: vec!["id".to_owned()],
            unique: false,
            using: None,
        },
    ];
    table.foreign_keys = vec![ForeignKey {
        name: "parent".to_owned(),
        index: "parent".to_owned(),
        columns: vec!["id".to_owned()],
        ref_table: "users".to_owned(),
        ref_columns: vec!["id".to_owned()],
        ref_index: None,
        on_delete: RefAction::Restrict,
        on_update: RefAction::NoAction,
    }];
    table.options = [
        ("charset", "utf8mb4"),
        ("collation", "utf8mb4_general_ci"),
        ("engine", "InnoDB"),
        ("row_format", "Dynamic"),
    ]
    .iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();

    let mut actual = DbSchema::default();
    actual.tables.insert("users".to_owned(), table.clone());
    actual
        .tables
        .insert("legacy".to_owned(), TableSchema::new("legacy"));

    let result = drift(&actual, &expected);
    assert!(result.is_empty(), "{:#?}", result.ops);
    assert_eq!(result.extra, ["legacy"]);

    table.columns[3].db_type = ColumnType::Varchar(50);
    table
        .options
        .insert("collation".to_owned(), "utf8mb4_bin".to_owned());
    actual.tables.insert("users".to_owned(), table);
    let result = drift(&actual, &expected);
    assert_eq!(
        result.ops.iter().map(describe).collect::<Vec<_>>(),
        ["options users", "modify_column users.name"]
    );
    let lines = photonyx_sql_shared::compare::describe(&result);
    assert_eq!(
        lines[0].1[1],
        "column `name`: varchar(50) NOT NULL in the database, varchar(32) NOT NULL in the models"
    );
}

#[test]
fn import_round_trip() {
    let mut users = TableSchema::new("users");
    users.columns = vec![
        ColumnSchema {
            auto_increment: true,
            ..column(
                "id",
                ColumnType::Int {
                    size: IntSize::Normal,
                    unsigned: true,
                },
                false,
                None,
            )
        },
        column("email", ColumnType::Varchar(64), true, None),
        ColumnSchema {
            collation: Some("utf8mb4_bin".to_owned()),
            ..column(
                "token",
                ColumnType::Char(32),
                false,
                Some(DefaultValue::Str("it's \"x\"".to_owned())),
            )
        },
        column(
            "group",
            ColumnType::Varchar(32),
            false,
            Some(DefaultValue::Str("user".to_owned())),
        ),
        column(
            "ratio",
            ColumnType::Float,
            true,
            Some(DefaultValue::Float(2.0)),
        ),
        column(
            "half",
            ColumnType::Double,
            false,
            Some(DefaultValue::Float(0.5)),
        ),
        column(
            "flag",
            ColumnType::Bool,
            true,
            Some(DefaultValue::Bool(false)),
        ),
        column(
            "kind",
            ColumnType::Enum(vec!["a".to_owned(), "top-up".to_owned()]),
            false,
            Some(DefaultValue::Str("top-up".to_owned())),
        ),
        column(
            "created-at",
            ColumnType::DateTime,
            false,
            Some(DefaultValue::Now),
        ),
        column("on", ColumnType::Text, true, None),
        column("data", ColumnType::Json, true, None),
        column(
            "parent_id",
            ColumnType::Int {
                size: IntSize::Normal,
                unsigned: true,
            },
            true,
            None,
        ),
        column("geo", ColumnType::Other("point".to_owned()), true, None),
    ];
    users.primary = vec!["id".to_owned()];
    users.indexes = vec![
        IndexSchema {
            name: "email".to_owned(),
            columns: vec!["email".to_owned()],
            unique: true,
            using: None,
        },
        IndexSchema {
            name: "parent_id".to_owned(),
            columns: vec!["parent_id".to_owned()],
            unique: false,
            using: Some("hash".to_owned()),
        },
    ];
    users.foreign_keys = vec![ForeignKey {
        name: "users_ibfk_1".to_owned(),
        index: "parent_id".to_owned(),
        columns: vec!["parent_id".to_owned()],
        ref_table: "users".to_owned(),
        ref_columns: vec!["id".to_owned()],
        ref_index: None,
        on_delete: RefAction::SetNull,
        on_update: RefAction::Cascade,
    }];
    users.options = [
        ("charset", "utf8mb4"),
        ("collation", "utf8mb4_general_ci"),
        ("engine", "InnoDB"),
    ]
    .iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();

    let mut accounts = TableSchema::new("bank_accounts");
    accounts.columns = vec![
        column(
            "userId",
            ColumnType::Int {
                size: IntSize::Normal,
                unsigned: true,
            },
            false,
            None,
        ),
        column("email", ColumnType::Varchar(64), true, None),
    ];
    accounts.indexes = vec![IndexSchema {
        name: "accounts_email".to_owned(),
        columns: vec!["email".to_owned()],
        unique: false,
        using: None,
    }];
    accounts.foreign_keys = vec![ForeignKey {
        name: "accounts_email".to_owned(),
        index: "accounts_email".to_owned(),
        columns: vec!["email".to_owned()],
        ref_table: "users".to_owned(),
        ref_columns: vec!["email".to_owned()],
        ref_index: Some("email".to_owned()),
        on_delete: RefAction::NoAction,
        on_update: RefAction::Restrict,
    }];
    accounts.options = [
        ("charset", "utf8mb4"),
        ("collation", "utf8mb4_bin"),
        ("engine", "InnoDB"),
    ]
    .iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();

    let mut schema = DbSchema::default();
    schema.tables.insert("users".to_owned(), users);
    schema.tables.insert("bank_accounts".to_owned(), accounts);

    let defaults = [mysql_block(&[
        ("charset", "utf8mb4"),
        ("collation", "utf8mb4_general_ci"),
        ("engine", "InnoDB"),
    ])];
    let draft = import(&schema, "main", Path::new("main"), &TestDialect, &defaults).unwrap();
    let names: Vec<&str> = draft
        .group
        .entities
        .iter()
        .map(|entity| entity.name.as_str())
        .collect();
    assert_eq!(names, ["BankAccount", "User", "UserKind"]);
    assert!(
        draft
            .notes
            .iter()
            .any(|note| note.contains("users.geo") && note.contains("point")),
        "{:#?}",
        draft.notes
    );
    assert!(
        draft
            .notes
            .iter()
            .any(|note| note.contains("tinyint(1) imported as bool: users.flag")),
        "{:#?}",
        draft.notes
    );

    let mut errors = Vec::new();
    let mut entities = Vec::new();
    let mut texts = BTreeMap::new();
    for entity in &draft.group.entities {
        let yml = emit::entity_to_yml(entity, &["imported".to_owned()]);
        entities.push(
            parse_entity(
                &Path::new("main").join(format!("{}.yml", entity.name)),
                &yml,
                &mut errors,
            )
            .expect("entity"),
        );
        texts.insert(entity.name.clone(), yml);
    }

    assert!(errors.is_empty(), "{errors:#?}");
    let set = ModelSet {
        groups: vec![Group {
            name: "main".to_owned(),
            dir: "main".into(),
            entities,
        }],
    };
    photonyx_models::check::check(&set, &mut errors);
    assert!(errors.is_empty(), "{errors:#?}\n{texts:#?}");

    assert_eq!(
        texts["User"],
        r#"# imported
kind: table
table: users
fields:
  id:         { type: u32, auto: true }
  email:      ?string(64)
  token:      { type: char(32), default: "it's \"x\"", mysql: { collation: utf8mb4_bin } }
  group:      { type: string(32), default: user }
  ratio:      { type: ?f32, default: 2 }
  half:       { type: f64, default: 0.5 }
  flag:       { type: ?bool, default: false }
  kind:       { type: enum, enum: UserKind, default: top_up }
  created_at: { type: datetime, column: "created-at", default: now }
  on_:        { type: ?text, column: "on" }
  data:       ?json
  parent_id:  ?u32
indexes:
  primary:   [id]
  email:     { columns: [email], unique: true }
  parent_id: { columns: [parent_id], link: User, delete: set_null, update: cascade, constraint: users_ibfk_1, mysql: { using: hash } }
"#
    );
    assert_eq!(
        texts["UserKind"],
        "# imported\nkind: enum\nvalues:\n  a:\n  top_up: { db: \"top-up\" }\n"
    );
    assert!(
        texts["BankAccount"]
            .contains("accounts_email: { columns: [email], link: User.email, delete: restrict }"),
        "{}",
        texts["BankAccount"]
    );
    assert!(
        texts["BankAccount"].ends_with("mysql: { collation: utf8mb4_bin }\n"),
        "{}",
        texts["BankAccount"]
    );

    // `geo` has no model type
    let result = drift(
        &schema,
        &to_db(&set, "main", &TestDialect, &defaults).unwrap(),
    );
    assert_eq!(
        result.ops.iter().map(describe).collect::<Vec<_>>(),
        ["drop_column users.geo"]
    );
}

#[test]
fn model_names_from_tables() {
    let name = |table: &str| model_name(table).0;
    assert_eq!(name("users"), "User");
    assert_eq!(name("bank_accounts"), "BankAccount");
    assert_eq!(name("categories"), "Category");
    assert_eq!(name("statuses"), "Status");
    assert_eq!(name("promocode_uses"), "PromocodeUse");
    assert_eq!(name("boxes"), "Box");
    assert_eq!(name("service_traffic"), "ServiceTraffic");
    assert!(model_name("service_traffic").1);
    assert!(!model_name("users").1);
}

#[test]
fn drift_compares_update_rule() {
    let schema = |on_update: RefAction| {
        let mut table = TableSchema::new("users");
        table.foreign_keys = vec![ForeignKey {
            name: "parent".to_owned(),
            index: "parent".to_owned(),
            columns: vec!["parent".to_owned()],
            ref_table: "users".to_owned(),
            ref_columns: vec!["id".to_owned()],
            ref_index: None,
            on_delete: RefAction::Restrict,
            on_update,
        }];

        let mut result = DbSchema::default();
        result.tables.insert("users".to_owned(), table);
        return result;
    };

    let same = drift(&schema(RefAction::Restrict), &schema(RefAction::NoAction));
    assert!(same.is_empty(), "{:#?}", same.ops);

    let differs = drift(&schema(RefAction::Cascade), &schema(RefAction::NoAction));
    assert_eq!(
        differs.ops.iter().map(describe).collect::<Vec<_>>(),
        ["drop_fk users.parent", "add_fk users.parent"]
    );
}
