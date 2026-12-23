//! DDL snapshots of a real dialect are in photonyx-mysql (`dialect_tests.rs`).

use common::*;
use photonyx_models::{check::check, ir::*, parse::parse_entity, snapshot};
use photonyx_sql_shared::{
    danger::DangerKind,
    migration::{self, TableAction},
    plan,
    schema::*,
    Op, Plan, Statement,
};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

mod common;

fn empty() -> ModelSet {
    return ModelSet {
        groups: vec![Group::new_detached("main".to_owned())],
    };
}

fn plan_of(from: &ModelSet, to: &ModelSet) -> Plan {
    return plan(from, to, "main", &TestDialect, &[]).expect("plan");
}

fn ops_of(result: &Plan) -> Vec<String> {
    return result.ops.iter().map(describe).collect();
}

const A_B_CYCLE_A: &str = "
kind: table
table: a
fields:
  id: u32
  b_id: ?u32
indexes:
  primary: [id]
  fk_a_b: { columns: [b_id], link: B }
";

const A_B_CYCLE_B: &str = "
kind: table
table: b
fields:
  id: u32
  a_id: ?u32
  parent: ?u32
indexes:
  primary: [id]
  fk_b_a: { columns: [a_id], link: A, delete: set_null }
  fk_b_parent: { columns: [parent], link: B }
";

#[test]
fn cyclic_foreign_keys() {
    let result = plan_of(&empty(), &models(&[("A", A_B_CYCLE_A), ("B", A_B_CYCLE_B)]));

    // `a` goes first (by name) without the FK that closes the cycle; self-reference stays inline
    assert_eq!(
        ops_of(&result),
        [
            "create a []",
            "create b [fk_b_a,fk_b_parent]",
            "add_fk a.fk_a_b"
        ]
    );

    assert!(result.dangers.is_empty());
    assert_eq!(
        result
            .changes
            .iter()
            .map(|change| (change.table.as_str(), change.action))
            .collect::<Vec<_>>(),
        [("a", TableAction::Create), ("b", TableAction::Create)]
    );
}

#[test]
fn dependency_order_without_cycles() {
    let c = "kind: table\ntable: c\nfields:\n  id: u32\n  a_id: u32\nindexes:\n  primary: [id]\n  a_id: { columns: [a_id], link: Z }\n";
    let z = "kind: table\ntable: z\nfields:\n  id: u32\nindexes:\n  primary: [id]\n";
    let result = plan_of(&empty(), &models(&[("C", c), ("Z", z)]));

    // `z` is referenced by `c`, so it is created first despite the name order
    assert_eq!(ops_of(&result), ["create z []", "create c [a_id]"]);
}

#[test]
fn composite_fk_to_unique_index() {
    let account = "
kind: table
table: accounts
fields:
  id: u32
  group: string(32)
  email: { type: string(64), column: email_address }
indexes:
  primary: [id]
  group_email_unique: { columns: [group, email], unique: true }
";

    let invite = "
kind: table
table: invites
fields:
  id: u32
  group: ?string(32)
  email: ?string(64)
indexes:
  primary: [id]
  group_email_fk: { columns: [group, email], link: Account.group_email_unique, delete: cascade, constraint: invites_account_fk }
";

    let set = models(&[("Account", account), ("Invite", invite)]);
    let result = plan_of(&empty(), &set);
    assert_eq!(
        ops_of(&result),
        ["create accounts []", "create invites [invites_account_fk]"]
    );

    let invites = match &result.ops[1] {
        Op::CreateTable(table) => table,
        other => panic!("unexpected {other:?}"),
    };

    assert_eq!(
        invites.foreign_keys,
        [ForeignKey {
            name: "invites_account_fk".to_owned(),
            index: "group_email_fk".to_owned(),
            columns: vec!["group".to_owned(), "email".to_owned()],
            ref_table: "accounts".to_owned(),
            ref_columns: vec!["group".to_owned(), "email_address".to_owned()],
            ref_index: Some("group_email_unique".to_owned()),
            on_delete: RefAction::Cascade,
            on_update: RefAction::NoAction
        }]
    );
    assert_eq!(
        invites
            .indexes
            .iter()
            .map(|index| index.name.as_str())
            .collect::<Vec<_>>(),
        ["group_email_fk"]
    );

    let account_wider = account.replace("[group, email], unique", "[group, email, id], unique");
    let invite_wider = invite
        .replace(
            "id: u32\n  group: ?string(32)",
            "id: u32\n  account_id: ?u32\n  group: ?string(32)",
        )
        .replace(
            "columns: [group, email], link",
            "columns: [group, email, account_id], link",
        );
    let result = plan_of(
        &set,
        &models(&[("Account", &account_wider), ("Invite", &invite_wider)]),
    );
    assert_eq!(
        ops_of(&result),
        [
            "drop_fk invites.invites_account_fk",
            "drop_index accounts.group_email_unique",
            "drop_index invites.group_email_fk",
            "add_column invites.account_id after id",
            "add_index accounts.group_email_unique",
            "add_index invites.group_email_fk",
            "add_fk invites.invites_account_fk"
        ]
    );
}

const USER: &str = "
kind: table
table: users
fields:
  id: { type: u32, auto: true }
  email: ?string(64)
indexes:
  primary: [id]
";

const LEGACY: &str = "
kind: table
table: legacy
fields:
  id: u32
  user_id: u32
indexes:
  primary: [id]
  user_id: { columns: [user_id], link: User }
";

#[test]
fn tombstone_drops_table_last() {
    let note = "kind: table\ntable: notes\nfields:\n  id: u32\n  legacy_id: ?u32\nindexes:\n  primary: [id]\n  legacy_id: { columns: [legacy_id], link: Legacy }\n";
    let note_unlinked = "kind: table\ntable: notes\nfields:\n  id: u32\n  legacy_id: ?u32\nindexes:\n  primary: [id]\n  legacy_id: [legacy_id]\n";
    let snapshot = models(&[("User", USER), ("Legacy", LEGACY), ("Note", note)]);

    let tombstone = format!("{LEGACY}deleted: true\n");
    let result = plan_of(
        &snapshot,
        &models(&[
            ("User", USER),
            ("Legacy", &tombstone),
            ("Note", note_unlinked),
        ]),
    );
    // the index stays (same columns), only the FK goes
    assert_eq!(ops_of(&result), ["drop_fk notes.legacy_id", "drop legacy"]);
    assert_eq!(result.dangers.len(), 1);
    assert_eq!(result.dangers[0].kind, DangerKind::DropTable);
    assert_eq!(result.dangers[0].op_idx, 1);

    let applied = models(&[
        ("User", USER),
        ("Legacy", &tombstone),
        ("Note", note_unlinked),
    ]);
    let result = plan_of(
        &applied,
        &models(&[("User", USER), ("Note", note_unlinked)]),
    );
    assert!(result.ops.is_empty());
    assert!(result.untracked.is_empty());

    let result = plan_of(&empty(), &models(&[("User", USER), ("Legacy", &tombstone)]));
    assert_eq!(ops_of(&result), ["create users []"]);

    let error = plan(
        &snapshot,
        &models(&[("User", USER), ("Legacy", &tombstone), ("Note", note)]),
        "main",
        &TestDialect,
        &[],
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("marked `deleted: true`"),
        "{error}"
    );
}

#[test]
fn removed_model_without_tombstone_is_only_reported() {
    let result = plan_of(
        &models(&[("User", USER), ("Legacy", LEGACY)]),
        &models(&[("User", USER)]),
    );
    assert!(result.ops.is_empty());
    assert_eq!(result.untracked, ["legacy"]);
}

#[test]
fn enum_storage_kinds() {
    let account = |values: &str| -> ModelSet {
        let group = format!("kind: enum\nvalues:\n{values}");
        let table = "
kind: table
table: accounts
fields:
  id: u32
  as_string: { type: string(32), enum: Group, default: support }
  as_int: { type: u8, enum: Group, default: support }
  as_native: { type: enum, enum: Group, default: support }
indexes:
  primary: [id]
";
        return models(&[("Group", &group), ("Account", table)]);
    };

    let before = account("  user: { int: 0 }\n  support: { int: 1, db: help }\n");
    let result = plan_of(&empty(), &before);
    let table = match &result.ops[0] {
        Op::CreateTable(table) => table,
        other => panic!("unexpected {other:?}"),
    };

    let column = |name: &str| table.find_column(name).unwrap().clone();
    assert_eq!(column("as_string").db_type, ColumnType::Varchar(32));
    assert_eq!(
        column("as_string").default,
        Some(DefaultValue::Str("help".to_owned()))
    );
    assert_eq!(
        column("as_int").db_type,
        ColumnType::Int {
            size: IntSize::Tiny,
            unsigned: true
        }
    );
    assert_eq!(column("as_int").default, Some(DefaultValue::Int(1)));
    assert_eq!(
        column("as_native").db_type,
        ColumnType::Enum(vec!["user".to_owned(), "help".to_owned()])
    );
    assert_eq!(
        column("as_native").default,
        Some(DefaultValue::Str("help".to_owned()))
    );

    let added =
        account("  user: { int: 0 }\n  support: { int: 1, db: help }\n  admin: { int: 2 }\n");
    let result = plan_of(&before, &added);
    assert_eq!(ops_of(&result), ["modify_column accounts.as_native"]);
    assert!(result.dangers.is_empty());

    let result = plan_of(&added, &before);
    assert_eq!(ops_of(&result), ["modify_column accounts.as_native"]);
    assert_eq!(
        result
            .dangers
            .iter()
            .map(|danger| danger.kind)
            .collect::<Vec<_>>(),
        [DangerKind::Narrowing]
    );
}

#[test]
fn alter_order_and_dangers() {
    let before = models(&[(
        "User",
        "
kind: table
table: users
fields:
  id: { type: u32, auto: true }
  email: string(64)
  label: ?string(32)
  score: u32
  ref_id: ?u32
indexes:
  primary: [id]
  email: { columns: [email], unique: true }
  ref_id: { columns: [ref_id], link: User }
",
    )]);

    let after = models(&[(
        "User",
        "
kind: table
table: users
fields:
  id: { type: u64, auto: true }
  email: string(32)
  score: i32
  nick: string(16)
  ref_id: ?u64
  note: { type: string(16), default: '' }
indexes:
  primary: [id]
  email: [email]
  ref_id: { columns: [ref_id], link: User, delete: cascade }
",
    )]);

    let result = plan_of(&before, &after);
    assert_eq!(
        ops_of(&result),
        [
            "drop_fk users.ref_id",
            "drop_index users.email",
            "drop_column users.label",
            "modify_column users.id",
            "modify_column users.email",
            "modify_column users.score",
            "modify_column users.ref_id",
            "add_column users.nick after score",
            "add_column users.note after ref_id",
            "add_index users.email",
            "add_fk users.ref_id"
        ]
    );

    let dangers: Vec<(DangerKind, &str)> = result
        .dangers
        .iter()
        .map(|danger| (danger.kind, danger.details.as_str()))
        .collect();
    assert_eq!(
        dangers,
        [
            (DangerKind::DropColumn, "label"),
            (DangerKind::Narrowing, "email varchar(64) --> varchar(32)"),
            (DangerKind::Narrowing, "score int unsigned --> int"),
            (DangerKind::NotNullWithoutDefault, "nick")
        ]
    );

    assert_eq!(result.changes.len(), 1);
    assert_eq!(result.changes[0].describe(), "ALTER TABLE  -fk(ref_id) -index(email) -label ~id ~email ~score ~ref_id +nick +note +index(email) +fk(ref_id)");
}

#[test]
fn retyped_column_recreates_foreign_keys_on_both_sides() {
    let owner = |id: &str| {
        format!("kind: table\ntable: owners\nfields:\n  id: {id}\nindexes:\n  primary: [id]\n")
    };
    let pet = |owner_id: &str| {
        format!("kind: table\ntable: pets\nfields:\n  id: u32\n  owner_id: {owner_id}\nindexes:\n  primary: [id]\n  owner_id: {{ columns: [owner_id], link: Owner }}\n")
    };

    let before = models(&[("Owner", &owner("u32")), ("Pet", &pet("u32"))]);
    let after = models(&[("Owner", &owner("u64")), ("Pet", &pet("u64"))]);
    assert_eq!(
        ops_of(&plan_of(&before, &after)),
        [
            "drop_fk pets.owner_id",
            "modify_column owners.id",
            "modify_column pets.owner_id",
            "add_fk pets.owner_id"
        ]
    );
}

#[test]
fn auto_increment_needs_a_key() {
    let before = models(&[("Code", "kind: table\ntable: codes\nfields:\n  id: { type: u32, auto: true }\n  code: string(8)\nindexes:\n  primary: [id]\n")]);
    let after = models(&[("Code", "kind: table\ntable: codes\nfields:\n  id: u32\n  code: string(8)\nindexes:\n  primary: [code]\n")]);

    assert_eq!(
        ops_of(&plan_of(&before, &after)),
        [
            "modify_column codes.id",
            "drop_pk codes",
            "add_pk codes(code)"
        ]
    );
    assert_eq!(
        ops_of(&plan_of(&after, &before)),
        [
            "drop_pk codes",
            "add_pk codes(id)",
            "modify_column codes.id"
        ]
    );

    let with_new = models(&[("Code", "kind: table\ntable: codes\nfields:\n  seq: { type: u64, auto: true }\n  id: u32\n  code: string(8)\nindexes:\n  primary: [code]\n  seq: { columns: [seq], unique: true }\n")]);
    let result = plan_of(&after, &with_new);
    assert_eq!(
        ops_of(&result),
        [
            "add_column codes.seq after -",
            "add_index codes.seq",
            "modify_column codes.seq"
        ]
    );
    assert_eq!(
        result.changes[0].describe(),
        "ALTER TABLE  +seq +index(seq)"
    );
}

#[test]
fn primary_key_change() {
    let before = models(&[("Price", "kind: table\ntable: prices\nfields:\n  tariff: u32\n  period: u32\nindexes:\n  primary: [tariff]\n")]);
    let after = models(&[("Price", "kind: table\ntable: prices\nfields:\n  tariff: u32\n  period: u32\nindexes:\n  primary: [tariff, period]\n")]);
    assert_eq!(
        ops_of(&plan_of(&before, &after)),
        ["drop_pk prices", "add_pk prices(tariff,period)"]
    );

    let without = models(&[(
        "Price",
        "kind: table\ntable: prices\nfields:\n  tariff: u32\n  period: u32\n",
    )]);
    assert_eq!(ops_of(&plan_of(&before, &without)), ["drop_pk prices"]);
}

#[test]
fn snapshot_round_trip() {
    let set = models(&[
		("User", "kind: table\ntable: users\nfields:\n  id: { type: u32, auto: true }\n  ratio: { type: f64, default: 2.5 }\n  flag: { type: ?bool, default: false }\n  at: { type: datetime, default: now }\n  group: { type: string(32), enum: Group, default: admin }\n  mail: { type: ?string(64), column: email, mysql: { collation: utf8mb4_bin } }\nindexes:\n  primary: [id]\n  mail: { columns: [mail], unique: true, mysql: { using: hash } }\nmysql: { charset: utf8mb4 }\n"),
		("Group", "kind: enum\nvalues:\n  user: { int: 0, doc: Client }\n  admin: { int: 1, db: root }\n")
	]);

    let root = snapshot::to_json(&set, "main").unwrap();
    let text = snapshot::pretty(&root);
    let parsed = json::parse(&text).unwrap();
    assert!(snapshot::is_same(&root, &parsed));

    let (restored, db) = snapshot::from_json(&parsed).unwrap();
    assert_eq!(db, "main");
    assert!(snapshot::is_same(
        &root,
        &snapshot::to_json(&restored, "main").unwrap()
    ));
    assert!(plan_of(&restored, &set).ops.is_empty());

    // docs are not a part of the snapshot
    assert!(!text.contains("Client"));
    assert!(
        text.contains(r#"{ "auto": true, "name": "id", "type": "u32" }"#),
        "{text}"
    );
}

#[test]
fn snapshot_copies_external_entities() {
    let mut errors = Vec::new();
    let user = parse_entity(Path::new("main/User.yml"), "kind: table\ntable: users\nfields:\n  id: u32\n  currency: { type: char(3), enum: shared.Currency }\nindexes:\n  primary: [id]\n", &mut errors).unwrap();
    let currency = parse_entity(
        Path::new("shared/Currency.yml"),
        "kind: enum\nvalues: [RUB, USD]\n",
        &mut errors,
    )
    .unwrap();
    let unused = parse_entity(
        Path::new("shared/Unused.yml"),
        "kind: enum\nvalues: [a]\n",
        &mut errors,
    )
    .unwrap();
    let set = ModelSet {
        groups: vec![
            Group {
                name: "main".to_owned(),
                dir: "main".into(),
                entities: vec![user],
            },
            Group {
                name: "shared".to_owned(),
                dir: "shared".into(),
                entities: vec![currency, unused],
            },
        ],
    };
    check(&set, &mut errors);
    assert!(errors.is_empty(), "{errors:#?}");

    let root = snapshot::to_json(&set, "main").unwrap();
    assert!(root["external"]["shared"]["Currency"].is_object());
    assert!(root["external"]["shared"]["Unused"].is_null());

    let (restored, _) = snapshot::from_json(&root).unwrap();
    assert!(plan(&restored, &set, "main", &TestDialect, &[])
        .unwrap()
        .ops
        .is_empty());
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "photonyx-sql-shared-test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    return dir;
}

#[test]
fn migration_files() {
    let dir = temp_dir();
    assert_eq!(
        migration::next_file_name(&dir, "20261023", "users-add-nick").unwrap(),
        "20261023-001-users-add-nick.sql"
    );
    assert!(migration::read_snapshot(&dir).unwrap().is_none());

    migration::write_files(&[
        (dir.join("20261023-001-a.sql"), "SELECT 1;\n".to_owned()),
        (dir.join("20261023-007-b.sql"), "SELECT 1;\n".to_owned()),
        (dir.join("20261022-009-c.sql"), "SELECT 1;\n".to_owned()),
    ])
    .unwrap();
    assert_eq!(
        migration::next_file_name(&dir, "20261023", "x").unwrap(),
        "20261023-008-x.sql"
    );
    assert_eq!(
        migration::next_file_name(&dir, "20261024", "x").unwrap(),
        "20261024-001-x.sql"
    );

    // no temporary files are left
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|name| !name.starts_with('.')), "{names:?}");

    fs::write(dir.join(migration::SNAPSHOT_FILE), "<<<<<<< HEAD\n").unwrap();
    let error = migration::read_snapshot(&dir).unwrap_err();
    assert!(
        format!("{error:?}").contains("onyx models snapshot"),
        "{error:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn migration_names() {
    let user_nick = "kind: table\ntable: users\nfields:\n  id: { type: u32, auto: true }\n  email: ?string(64)\n  nick: ?string(16)\nindexes:\n  primary: [id]\n";
    let result = plan_of(&models(&[("User", USER)]), &models(&[("User", user_nick)]));
    assert_eq!(migration::derive_name(&result.changes), "users-add-nick");

    let result = plan_of(&empty(), &models(&[("A", A_B_CYCLE_A), ("B", A_B_CYCLE_B)]));
    assert_eq!(migration::derive_name(&result.changes), "create-a-b");

    assert_eq!(
        migration::slug("Users: add Company name!"),
        "users-add-company-name"
    );
    assert_eq!(
        migration::slug(&"long-words".repeat(10)),
        "long-wordslong-wordslong-wordslong-wordslong-wordslong"
    );
}

#[test]
fn compose_tracks_lines() {
    let statements = vec![
        Statement {
            sql: "CREATE TABLE a (\n  id int\n)".to_owned(),
            op_idx: 0,
        },
        Statement {
            sql: "ALTER TABLE a ADD x int".to_owned(),
            op_idx: 1,
        },
        Statement {
            sql: "ALTER TABLE a DROP y".to_owned(),
            op_idx: 2,
        },
    ];

    let text = migration::compose(
        &["header".to_owned(), String::new(), "a  ALTER".to_owned()],
        &statements,
        4,
    );
    let lines: Vec<&str> = text.text.lines().collect();
    assert_eq!(text.op_lines, [Some(5), Some(9), Some(10), None]);
    assert_eq!(lines[4], "CREATE TABLE a (");
    assert_eq!(lines[8], "ALTER TABLE a ADD x int;");
    assert_eq!(lines[9], "ALTER TABLE a DROP y;");
    assert_eq!(lines[1], "-- ");
}

// Only PostgreSQL has these operations
#[test]
fn enum_types_and_update_now() {
    use photonyx_sql_shared::{diff, Op};

    let column = |name: &str, ty: ColumnType| ColumnSchema::new(name, ty, true);
    let table = |columns: Vec<ColumnSchema>| {
        let mut result = TableSchema::new("t");
        result.columns = columns;
        result
    };
    let schema = |tables: Vec<TableSchema>, types: &[(&str, &[&str])]| DbSchema {
        tables: tables
            .into_iter()
            .map(|table| (table.name.clone(), table))
            .collect(),
        enum_types: types
            .iter()
            .map(|(name, values)| {
                (
                    name.to_string(),
                    values.iter().map(|value| value.to_string()).collect(),
                )
            })
            .collect(),
    };
    let names = |ops: &[Op]| {
        ops.iter()
            .map(|op| match op {
                Op::CreateEnumType { name, .. } => format!("create_type {name}"),
                Op::AddEnumValues { name, to, .. } => {
                    format!("add_values {name}({})", to.join(","))
                }
                Op::RecreateEnumType { name, columns, .. } => format!(
                    "recreate_type {name} [{}]",
                    columns
                        .iter()
                        .map(|(table, column)| format!("{table}.{}", column.name))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                Op::DropEnumType { name } => format!("drop_type {name}"),
                Op::SetUpdateNow { table, columns } => {
                    format!("update_now {table}({})", columns.join(","))
                }
                Op::CreateUpdateNowFunction => "create_function".to_owned(),
                Op::DropUpdateNowFunction => "drop_function".to_owned(),
                Op::AddColumn { column, .. } => format!("add_column {}", column.name),
                Op::DropColumn { column, .. } => format!("drop_column {column}"),
                Op::ModifyColumn { to, .. } => format!("modify_column {}", to.name),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };

    let kind = || column("kind", ColumnType::EnumType("kind".to_owned()));
    let stamp = |update_now: bool| ColumnSchema {
        on_update_now: update_now,
        ..column("at", ColumnType::DateTime)
    };

    let before = schema(vec![table(vec![column("id", ColumnType::Text)])], &[]);
    let after = schema(
        vec![table(vec![
            column("id", ColumnType::Text),
            kind(),
            stamp(true),
        ])],
        &[("kind", &["a", "b"])],
    );
    assert_eq!(
        names(&diff(&before, &after).ops),
        [
            "create_type kind",
            "create_function",
            "add_column kind",
            "add_column at",
            "update_now t(at)"
        ]
    );

    let added = schema(
        vec![table(vec![
            column("id", ColumnType::Text),
            kind(),
            stamp(true),
        ])],
        &[("kind", &["a", "c", "b"])],
    );
    assert_eq!(names(&diff(&after, &added).ops), ["add_values kind(a,c,b)"]);
    // the order of update-now columns does not matter
    let reordered = schema(
        vec![table(vec![
            stamp(true),
            column("id", ColumnType::Text),
            kind(),
        ])],
        &[("kind", &["b", "a"])],
    );
    assert_eq!(
        names(&diff(&after, &reordered).ops),
        ["recreate_type kind [t.kind]"]
    );

    assert_eq!(
        names(&diff(&after, &before).ops),
        [
            "drop_column kind",
            "drop_column at",
            "update_now t()",
            "drop_type kind",
            "drop_function"
        ]
    );
    let unstamped = schema(
        vec![table(vec![
            column("id", ColumnType::Text),
            kind(),
            stamp(false),
        ])],
        &[("kind", &["a", "b"])],
    );
    assert_eq!(
        names(&diff(&after, &unstamped).ops),
        ["modify_column at", "update_now t()", "drop_function"]
    );

    let summary = migration::summarize(&diff(&before, &after).ops);
    assert_eq!(
        summary
            .iter()
            .map(|change| format!("{} {}", change.table, change.describe()))
            .collect::<Vec<_>>(),
        ["kind CREATE TYPE", "t ALTER TABLE  +kind +at"]
    );
    assert_eq!(
        migration::derive_name(&migration::summarize(&diff(&after, &added).ops)),
        "kind-add-c"
    );
}

#[test]
fn update_policy_recreates_foreign_key() {
    let linked = |update: &str| {
        let legacy = LEGACY.replace("link: User }", &format!("link: User{update} }}"));
        return models(&[("User", USER), ("Legacy", &legacy)]);
    };

    let result = plan_of(&linked(""), &linked(", update: cascade"));
    assert_eq!(
        ops_of(&result),
        ["drop_fk legacy.user_id", "add_fk legacy.user_id"]
    );
    assert!(result.dangers.is_empty());
    match &result.ops[1] {
        Op::AddForeignKey { fk, .. } => assert_eq!(fk.on_update, RefAction::Cascade),
        other => panic!("unexpected {other:?}"),
    }

    let result = plan_of(&linked(""), &linked(", update: none"));
    assert!(result.ops.is_empty());
}
