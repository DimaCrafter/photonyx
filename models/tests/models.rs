#![cfg(feature = "parse")]

use photonyx_models::{ir::*, load_groups, runtime::RuntimeModels, to_runtime, Loaded};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn load_files(files: &[(&str, &str)]) -> Loaded {
    let dir = std::env::temp_dir().join(format!(
        "photonyx-models-test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);

    for (path, content) in files {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    let mut groups: Vec<(String, PathBuf)> = files
        .iter()
        .filter_map(|(path, _)| path.split_once('/'))
        .map(|(group, _)| (group.to_owned(), dir.join(group)))
        .collect();
    groups.sort();
    groups.dedup();
    let loaded = load_groups(&groups);
    let _ = fs::remove_dir_all(&dir);
    return loaded;
}

fn errors_of(files: &[(&str, &str)]) -> Vec<String> {
    return load_files(files)
        .errors
        .iter()
        .map(|error| error.to_string())
        .collect();
}

fn assert_error(files: &[(&str, &str)], needle: &str) {
    let errors = errors_of(files);
    assert!(
        errors.iter().any(|error| error.contains(needle)),
        "expected error containing {needle:?}, got {errors:#?}"
    );
}

const USER: &str = r#"
kind: table
table: users
fields:
  id:              { type: u32, auto: true }
  email:           ?string(64)
  phone:           ?string(20)
  password:        string(60)
  name:            string(50)
  surname:         string(50)
  patronymic:      ?string(50)
  group:           { type: string(32), enum: UserGroup, default: user }
  balance:         { type: i32, default: 0 }
  verify:          ?text
  createdAt:       { type: datetime, default: now }
  currency:        char(3)
  email_confirmed: { type: ?bool, default: false }
  language:        char(2)
  api_token:       ?string(32)
  ref_balance:     { type: i32, default: 0 }
  ref_percent:     { type: f32, default: 2 }
  ref_id:          ?u32
  pay_region:      ?char(2)
  company_name:    ?string(128)
indexes:
  primary: [id]
  email:   { columns: [email], unique: true }
  ref_id:  { columns: [ref_id], link: User, delete: restrict }
"#;

const USER_GROUP: &str = "kind: enum\nvalues: [user, support, admin]\n";

const SERVICE: &str = r#"
kind: table
table: services
fields:
  id:              { type: u32, auto: true }
  type:            { type: string(32), enum: ServiceType }
  tariffId:        u32
  userId:          u32
  parentServiceId: ?u32
  handler:         { type: string(32), default: "" }
  data:            text
  expireDate:      datetime
  status:          { type: string(32), enum: ServiceStatus }
  auto_renew:      { type: ?bool, default: false }
indexes:
  primary:  [id]
  tariffId: { columns: [tariffId], link: Tariff, delete: restrict, constraint: services_ibfk_1 }
  userId:   { columns: [userId], link: User, delete: restrict, constraint: services_ibfk_2 }
  services_ibfk_parent: { columns: [parentServiceId], link: Service, delete: restrict }
"#;

const SERVICE_STATUS: &str = r#"
kind: enum
values:
  registered: Зарегистрирована (ожидание оплаты)
  installing: Установка
  active: Активна
"#;

const SERVICE_TYPE: &str = "kind: enum\nvalues: [shared, vps]\n";
const TARIFF: &str = "kind: table\ntable: tariffs\nfields:\n  id: { type: u32, auto: true }\nindexes:\n  primary: [id]\n";

fn concept_files() -> Vec<(&'static str, &'static str)> {
    return vec![
        ("main/User.yml", USER),
        ("main/UserGroup.yml", USER_GROUP),
        ("main/Service.yml", SERVICE),
        ("main/ServiceStatus.yml", SERVICE_STATUS),
        ("main/ServiceType.yml", SERVICE_TYPE),
        ("main/Tariff.yml", TARIFF),
    ];
}

#[test]
fn concept_models_parse() {
    let loaded = load_files(&concept_files());
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    assert_eq!(loaded.files.len(), 6);

    let group = loaded.set.find_group("main").unwrap();
    let names: Vec<&str> = group
        .entities
        .iter()
        .map(|entity| entity.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "Service",
            "ServiceStatus",
            "ServiceType",
            "Tariff",
            "User",
            "UserGroup"
        ]
    );

    let user = match &group.find_entity("User").unwrap().kind {
        EntityKind::Table(table) => table,
        _ => panic!("User must be a table"),
    };

    assert_eq!(user.table, "users");
    assert_eq!(user.fields.len(), 20);
    assert_eq!(user.fields[0].name, "id");
    assert!(user.fields[0].auto);

    let email = user.find_field("email").unwrap();
    assert_eq!(email.field_type, FieldType::String(64));
    assert!(email.nullable);

    let group_field = user.find_field("group").unwrap();
    assert_eq!(
        group_field.enum_ref,
        Some(EntityRef {
            group: None,
            name: "UserGroup".to_owned()
        })
    );
    assert_eq!(group_field.default, Some(Default::Str("user".to_owned())));
    assert_eq!(
        user.find_field("createdAt").unwrap().default,
        Some(Default::Now)
    );
    assert_eq!(
        user.find_field("email_confirmed").unwrap().default,
        Some(Default::Bool(false))
    );
    assert_eq!(
        user.find_field("ref_percent").unwrap().default,
        Some(Default::Int(2))
    );

    assert_eq!(user.primary().unwrap().columns, ["id"]);
    let ref_id = user.find_index("ref_id").unwrap();
    let link = ref_id.link.as_ref().unwrap();
    assert_eq!(link.target.name, "User");
    assert_eq!(link.delete, LinkPolicy::Restrict);
    assert_eq!(link.update, LinkPolicy::None);

    let service = match &group.find_entity("Service").unwrap().kind {
        EntityKind::Table(table) => table,
        _ => panic!("Service must be a table"),
    };
    assert_eq!(
        service.find_index("userId").unwrap().constraint.as_deref(),
        Some("services_ibfk_2")
    );
    assert_eq!(
        service.find_field("handler").unwrap().default,
        Some(Default::Str(String::new()))
    );

    let status = match &group.find_entity("ServiceStatus").unwrap().kind {
        EntityKind::Enum(value) => value,
        _ => panic!("ServiceStatus must be an enum"),
    };
    assert_eq!(status.values[0].name, "registered");
    assert_eq!(
        status.values[0].doc.as_deref(),
        Some("Зарегистрирована (ожидание оплаты)")
    );
}

#[test]
fn enum_value_forms() {
    let loaded = load_files(&[
		("main/A.yml", "kind: enum\nvalues: [a, b]\n"),
		("main/B.yml", "kind: enum\nvalues:\n  a: First\n  b:\n"),
		("main/C.yml", "kind: enum\nvalues:\n  user: { int: 0 }\n  top_up: { int: 1, db: top-up, doc: Пополнение }\n")
	]);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);

    let group = loaded.set.find_group("main").unwrap();
    let c = match &group.find_entity("C").unwrap().kind {
        EntityKind::Enum(value) => value,
        _ => panic!(),
    };
    assert_eq!(c.values[1].int, Some(1));
    assert_eq!(c.values[1].db_name(), "top-up");
    assert_eq!(c.values[1].doc.as_deref(), Some("Пополнение"));
}

#[test]
fn cross_group_reference() {
    let loaded = load_files(&[
		("main/Order.yml", "kind: table\ntable: orders\nfields:\n  id: u32\n  currency: { type: char(3), enum: shared.Currency }\n  account: u32\nindexes:\n  primary: [id]\n  account: { columns: [account], link: shared.Account }\n"),
		("shared/Currency.yml", "kind: enum\nvalues: [RUB, USD]\n"),
		("shared/Account.yml", "kind: table\ntable: accounts\nfields:\n  id: u32\nindexes:\n  primary: [id]\n")
	]);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);

    let document = to_runtime(&loaded.set);
    assert_eq!(
        document.find_table("main", "Order").unwrap().columns[1]
            .enum_ref
            .as_deref(),
        Some("shared.Currency")
    );
    assert!(document.find_enum("main", "shared.Currency").is_some());
}

#[test]
fn runtime_json_snapshot() {
    let loaded = load_files(&[
		("main/User.yml", "kind: table\ntable: users\nfields:\n  id: { type: u32, auto: true }\n  email: ?string(64)\n  group: { type: string(32), enum: UserGroup, default: user }\n  createdAt: { type: datetime, column: created_at, default: now }\nindexes:\n  primary: [id]\n"),
		("main/UserGroup.yml", "kind: enum\nvalues:\n  user: { int: 0 }\n  support: { int: 1, db: help }\n")
	]);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);

    let document = to_runtime(&loaded.set);
    assert_eq!(
        document.to_canonical(),
        concat!(
            r#"{"dbs":{"main":{"enums":{"UserGroup":{"values":[{"int":0,"name":"user"},{"db":"help","int":1,"name":"support"}]}},"#,
            r#""tables":{"User":{"columns":[{"name":"id","nullable":false,"type":"u32"},{"name":"email","nullable":true,"type":"string(64)"},"#,
            r#"{"enum":"UserGroup","name":"group","nullable":false,"type":"string(32)"},{"column":"created_at","name":"createdAt","nullable":false,"type":"datetime"}],"#,
            r#""primary":["id"],"table":"users"}}}},"version":1}"#
        )
    );

    let parsed = RuntimeModels::parse(&document.to_canonical()).unwrap();
    assert_eq!(parsed, document);
    assert_eq!(parsed.to_canonical(), document.to_canonical());
}

#[test]
fn runtime_json_does_not_depend_on_key_order() {
    let a = load_files(&[
		("main/T.yml", "kind: table\ntable: t\nfields:\n  id: { type: u32, auto: true }\n  e: { type: ?string(8), enum: E, default: x }\nindexes:\n  primary: [id]\n"),
		("main/E.yml", "kind: enum\nvalues:\n  x: { int: 1, db: X }\n")
	]);
    let b = load_files(&[
		("main/T.yml", "indexes:\n  primary: [id]\nfields:\n  id: { auto: true, type: u32 }\n  e: { default: x, enum: E, type: ?string(8) }\ntable: t\nkind: table\n"),
		("main/E.yml", "values:\n  x: { db: X, int: 1 }\nkind: enum\n")
	]);
    assert!(a.errors.is_empty() && b.errors.is_empty());

    let (a, b) = (to_runtime(&a.set), to_runtime(&b.set));
    assert_eq!(a.to_canonical(), b.to_canonical());
    assert_eq!(a.hash_model("main", "T"), b.hash_model("main", "T"));
}

#[test]
fn model_hash_is_per_model() {
    let base = [
		("main/A.yml", "kind: table\ntable: a\nfields:\n  id: u32\n  s: { type: string(8), enum: E }\nindexes:\n  primary: [id]\n"),
		("main/B.yml", "kind: table\ntable: b\nfields:\n  id: u32\nindexes:\n  primary: [id]\n"),
		("main/E.yml", "kind: enum\nvalues: [x]\n")
	];
    let mut changed = base;
    changed[1].1 =
        "kind: table\ntable: b\nfields:\n  id: u32\n  extra: ?u8\nindexes:\n  primary: [id]\n";
    let mut enum_changed = base;
    enum_changed[2].1 = "kind: enum\nvalues: [x, y]\n";

    let base = to_runtime(&load_files(&base).set);
    let changed = to_runtime(&load_files(&changed).set);
    let enum_changed = to_runtime(&load_files(&enum_changed).set);

    let hash = base.hash_model("main", "A").unwrap();
    assert_eq!(hash.len(), 64);
    assert_eq!(Some(hash.clone()), changed.hash_model("main", "A"));
    assert_ne!(
        base.hash_model("main", "B"),
        changed.hash_model("main", "B")
    );

    // Enums used by the model are a part of its runtime description
    assert_ne!(Some(hash), enum_changed.hash_model("main", "A"));
}

#[test]
fn runtime_rejects_unknown_version() {
    let error = RuntimeModels::parse(r#"{"version":2,"dbs":{}}"#).unwrap_err();
    assert_eq!(
        error.to_string(),
        "models schema: unsupported version 2, expected 1"
    );
}

#[test]
fn deleted_tables_are_not_in_runtime() {
    let loaded = load_files(&[(
        "main/Old.yml",
        "kind: table\ntable: old\ndeleted: true\nfields:\n  id: u32\n",
    )]);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    assert!(to_runtime(&loaded.set).find_table("main", "Old").is_none());
}

#[test]
fn error_has_file_and_position() {
    let errors = errors_of(&[("main/T.yml", "kind: table\ntable: t\nfields:\n  id: u33\n")]);
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].ends_with("main/T.yml:4:7: field `id`: unknown type `u33` (expected u8..u64, i8..i64, f32, f64, bool, string(N), char(N), text, datetime, json, enum)"), "{}", errors[0]);
}

#[test]
fn invalid_yml() {
    assert_error(&[("main/T.yml", "kind: table\nfields: [\n")], "invalid yml");
}

#[test]
fn kind_is_required() {
    assert_error(
        &[("main/T.yml", "table: t\nfields:\n  id: u32\n")],
        "`kind` is required",
    );
}

#[test]
fn unknown_key() {
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  id: { type: u32, nullable: true }\n",
        )],
        "field `id`: unknown key `nullable`",
    );
}

#[test]
fn entity_name_must_be_identifier() {
    assert_error(
        &[("main/user-group.yml", USER_GROUP)],
        "entity name `user-group`",
    );
    assert_error(&[("main/struct.yml", USER_GROUP)], "entity name `struct`");
}

#[test]
fn field_name_must_not_clash_with_bindings() {
    assert_error(&[("main/Item.yml", "kind: table\ntable: items\nfields:\n  id: { type: u32, auto: true }\n  count: u32\nindexes:\n  primary: [id]\n")], "field name `count` is reserved");
}

#[test]
fn entity_names_unique_ignoring_case() {
    // `User.yml` and `user.yml` are one file on a case-insensitive FS, so the set is built in memory
    let entity = |name: &str| Entity {
        name: name.to_owned(),
        file: PathBuf::from(format!("main/{name}.yml")),
        kind: EntityKind::Enum(Enum {
            values: vec![EnumValue {
                name: "a".to_owned(),
                int: None,
                db: None,
                doc: None,
                pos: Pos::default(),
            }],
        }),
    };
    let set = ModelSet {
        groups: vec![Group {
            name: "main".to_owned(),
            dir: PathBuf::from("main"),
            entities: vec![entity("Status"), entity("status")],
        }],
    };

    let mut errors = Vec::new();
    photonyx_models::check::check(&set, &mut errors);
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("differs from `Status` only by case")),
        "{errors:#?}"
    );
}

#[test]
fn auto_requires_index() {
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  id: { type: u32, auto: true }\n",
        )],
        "`auto` field must be a part of some index",
    );
}

#[test]
fn link_target_must_exist() {
    assert_error(
		&[("main/T.yml", "kind: table\ntable: t\nfields:\n  id: u32\n  x: u32\nindexes:\n  primary: [id]\n  x: { columns: [x], link: Missing }\n")],
		"link target `Missing` not found"
	);
}

#[test]
fn link_target_index_must_be_unique() {
    assert_error(&[
		("main/A.yml", "kind: table\ntable: a\nfields:\n  id: u32\n  k: u32\nindexes:\n  primary: [id]\n  k: [k]\n"),
		("main/B.yml", "kind: table\ntable: b\nfields:\n  ak: u32\nindexes:\n  ak: { columns: [ak], link: A.k }\n")
	], "link target index `A.k` must be unique");
}

#[test]
fn link_column_count_must_match() {
    assert_error(&[
		("main/A.yml", "kind: table\ntable: a\nfields:\n  x: u32\n  y: u32\nindexes:\n  primary: [x, y]\n"),
		("main/B.yml", "kind: table\ntable: b\nfields:\n  ax: u32\nindexes:\n  ax: { columns: [ax], link: A }\n")
	], "has 1 columns, but the link target has 2");
}

#[test]
fn link_types_must_match_strictly() {
    assert_error(&[
		("main/A.yml", "kind: table\ntable: a\nfields:\n  id: u32\nindexes:\n  primary: [id]\n"),
		("main/B.yml", "kind: table\ntable: b\nfields:\n  a: i32\nindexes:\n  a: { columns: [a], link: A }\n")
	], "type of `a` (i32) must match `A.id` (u32) exactly");

    let errors = errors_of(&[
        (
            "main/A.yml",
            "kind: table\ntable: a\nfields:\n  id: u32\nindexes:\n  primary: [id]\n",
        ),
        (
            "main/B.yml",
            "kind: table\ntable: b\nfields:\n  a: ?u32\nindexes:\n  a: { columns: [a], link: A }\n",
        ),
    ]);
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn set_null_requires_nullable() {
    assert_error(&[
		("main/A.yml", "kind: table\ntable: a\nfields:\n  id: u32\nindexes:\n  primary: [id]\n"),
		("main/B.yml", "kind: table\ntable: b\nfields:\n  a: u32\nindexes:\n  a: { columns: [a], link: A, delete: set_null }\n")
	], "`delete: set_null` requires nullable `a`");
    assert_error(&[
		("main/A.yml", "kind: table\ntable: a\nfields:\n  id: u32\nindexes:\n  primary: [id]\n"),
		("main/B.yml", "kind: table\ntable: b\nfields:\n  a: u32\nindexes:\n  a: { columns: [a], link: A, update: set_null }\n")
	], "`update: set_null` requires nullable `a`");
}

#[test]
fn update_policy_errors() {
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  a: u32\nindexes:\n  a: { columns: [a], update: cascade }\n",
        )],
        "`update` requires `link`",
    );
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  a: u32\nindexes:\n  primary: [a]\n  a: { columns: [a], link: T, update: now }\n",
        )],
        "unknown update policy `now` (restrict, cascade, set_null, none)",
    );
}

#[test]
fn update_policy_round_trip() {
    use photonyx_models::{emit::entity_to_yml, snapshot};

    for (written, policy) in [
        ("", LinkPolicy::None),
        (", update: restrict", LinkPolicy::Restrict),
        (", update: cascade", LinkPolicy::Cascade),
        (", update: set_null", LinkPolicy::SetNull),
    ] {
        let index = format!("p: {{ columns: [p], link: T, delete: restrict{written} }}");
        let source = format!("kind: table\ntable: t\nfields:\n  id: u32\n  p: ?u32\nindexes:\n  primary: [id]\n  {index}\n");
        let loaded = load_files(&[("main/T.yml", &source)]);
        assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);

        let json = snapshot::to_json(&loaded.set, "main").unwrap();
        let text = snapshot::pretty(&json);
        assert_eq!(
            text.contains("\"update\""),
            policy != LinkPolicy::None,
            "{text}"
        );

        let (restored, _) = snapshot::from_json(&json).unwrap();
        for set in [&loaded.set, &restored] {
            let entity = set.find_group("main").unwrap().find_entity("T").unwrap();
            let table = match &entity.kind {
                EntityKind::Table(table) => table,
                _ => panic!("T must be a table"),
            };
            let link = table.find_index("p").unwrap().link.as_ref().unwrap();
            assert_eq!(link.update, policy);

            let yml = entity_to_yml(entity, &[]);
            assert!(yml.contains(&index.replace("p: {", "{")), "{yml}");
        }
    }
}

#[test]
fn enum_int_required_for_integer_storage() {
    assert_error(
        &[
            (
                "main/T.yml",
                "kind: table\ntable: t\nfields:\n  g: { type: u8, enum: G }\n",
            ),
            ("main/G.yml", "kind: enum\nvalues:\n  a: { int: 0 }\n  b:\n"),
        ],
        "enum value `b` needs `int:` because `T.g` stores G as u8",
    );
}

#[test]
fn enum_int_must_fit() {
    assert_error(
        &[
            (
                "main/T.yml",
                "kind: table\ntable: t\nfields:\n  g: { type: u8, enum: G }\n",
            ),
            (
                "main/G.yml",
                "kind: enum\nvalues:\n  a: { int: 0 }\n  b: { int: 300 }\n",
            ),
        ],
        "field `g`: G value `b` (int 300) does not fit into u8",
    );
}

#[test]
fn enum_string_must_fit() {
    assert_error(
        &[
            (
                "main/T.yml",
                "kind: table\ntable: t\nfields:\n  g: { type: string(5), enum: G }\n",
            ),
            ("main/G.yml", "kind: enum\nvalues: [short, toolong]\n"),
        ],
        "field `g`: G value `toolong` (\"toolong\") does not fit into string(5)",
    );
}

#[test]
fn default_must_match_type() {
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  n: { type: u8, default: 300 }\n",
        )],
        "default 300 does not fit into u8",
    );
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  b: { type: bool, default: 1 }\n",
        )],
        "default must be true or false",
    );
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  s: { type: string(2), default: abc }\n",
        )],
        "default \"abc\" is longer than 2",
    );
}

#[test]
fn enum_default_must_be_a_value() {
    assert_error(&[
		("main/T.yml", "kind: table\ntable: t\nfields:\n  g: { type: string(8), enum: G, default: nope }\n"),
		("main/G.yml", "kind: enum\nvalues: [a]\n")
	], "default `nope` is not a value of the enum");
}

#[test]
fn enum_reference_must_exist() {
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  g: { type: string(8), enum: G }\n",
        )],
        "enum `G` not found",
    );
}

#[test]
fn index_fields_must_exist() {
    assert_error(
        &[(
            "main/T.yml",
            "kind: table\ntable: t\nfields:\n  id: u32\nindexes:\n  primary: [idd]\n",
        )],
        "index `primary`: field `idd` not found",
    );
}

#[test]
fn files_for_depfile() {
    let loaded = load_files(&concept_files());
    let names: Vec<String> = loaded
        .files
        .iter()
        .map(|file: &PathBuf| file.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert!(names.contains(&"User.yml".to_owned()) && names.contains(&"Tariff.yml".to_owned()));
}

#[test]
fn emitted_yml_reads_back_the_same() {
    let loaded = load_files(&concept_files());
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);

    let mut files = Vec::new();
    for group in &loaded.set.groups {
        for entity in &group.entities {
            let text = photonyx_models::emit::entity_to_yml(entity, &["generated".to_owned()]);
            files.push((format!("{}/{}.yml", group.name, entity.name), text));
        }
    }

    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let again = load_files(&refs);
    assert!(again.errors.is_empty(), "{:#?}\n{files:#?}", again.errors);

    for group in &loaded.set.groups {
        let before = photonyx_models::snapshot::to_json(&loaded.set, &group.name).unwrap();
        let after = photonyx_models::snapshot::to_json(&again.set, &group.name).unwrap();
        assert!(
            photonyx_models::snapshot::is_same(&before, &after),
            "{}\n{}",
            photonyx_models::snapshot::pretty(&before),
            photonyx_models::snapshot::pretty(&after)
        );
    }

    // enum docs are kept, though the snapshot does not have them
    assert_eq!(
        to_runtime(&again.set).to_canonical(),
        to_runtime(&loaded.set).to_canonical()
    );
    assert!(
        files.iter().any(|(_, text)| text.contains("doc: ")),
        "{files:#?}"
    );
}

#[test]
fn emitted_scalars_are_quoted_when_needed() {
    use photonyx_models::emit::scalar;
    assert_eq!(scalar("user"), "user");
    assert_eq!(scalar("on"), "\"on\"");
    assert_eq!(scalar("Null"), "\"Null\"");
    assert_eq!(scalar(""), "\"\"");
    assert_eq!(scalar("12"), "\"12\"");
    assert_eq!(scalar("it's \"x\""), "\"it's \\\"x\\\"\"");
    assert_eq!(scalar("top-up"), "\"top-up\"");
}

const STAMPED: &str = "kind: table\ntable: stamped\nfields:\n  id: { type: u32, auto: true }\n  created: { type: datetime, default: now }\n  updated: { type: datetime, default: now, update: now }\n  touched: { type: ?datetime, update: now }\n  code: { type: string(36), mysql: { default: \"uuid()\" } }\nindexes:\n  primary: [id]\n";

#[test]
fn update_now_reads_writes_and_reads_back() {
    let loaded = load_files(&[("main/Stamped.yml", STAMPED)]);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);

    let EntityKind::Table(table) = &loaded.set.groups[0].entities[0].kind else {
        panic!("table expected")
    };
    let flags: Vec<(&str, bool)> = table
        .fields
        .iter()
        .map(|field| (field.name.as_str(), field.update_now))
        .collect();
    assert_eq!(
        flags,
        [
            ("id", false),
            ("created", false),
            ("updated", true),
            ("touched", true),
            ("code", false)
        ]
    );

    let snapshot = photonyx_models::snapshot::to_json(&loaded.set, "main").unwrap();
    assert_eq!(
        snapshot["entities"]["Stamped"]["fields"][2]["update"],
        "now"
    );
    let text = photonyx_models::emit::entity_to_yml(&loaded.set.groups[0].entities[0], &[]);
    assert!(text.contains("update: now"), "{text}");
    let again = load_files(&[("main/Stamped.yml", &text)]);
    assert!(photonyx_models::snapshot::is_same(
        &snapshot,
        &photonyx_models::snapshot::to_json(&again.set, "main").unwrap()
    ));
}

#[test]
fn update_now_requires_datetime() {
    assert_error(&[("main/T.yml", "kind: table\ntable: t\nfields:\n  id: { type: u32, auto: true }\n  n: { type: u32, update: now }\nindexes:\n  primary: [id]\n")], "`update: now` requires datetime");
    assert_error(&[("main/T.yml", "kind: table\ntable: t\nfields:\n  id: { type: u32, auto: true }\n  at: { type: datetime, update: later }\nindexes:\n  primary: [id]\n")], "the only value is `now`");
}
