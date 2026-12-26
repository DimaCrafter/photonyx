use photonyx_models::ir::*;
use std::{
    collections::BTreeMap,
    fmt::Write,
    path::{Component, Path, PathBuf},
};

const KEYWORDS: &[&str] = &[
    "addrspace",
    "align",
    "allowzero",
    "and",
    "anyframe",
    "anytype",
    "asm",
    "break",
    "callconv",
    "catch",
    "comptime",
    "const",
    "continue",
    "defer",
    "else",
    "enum",
    "errdefer",
    "error",
    "export",
    "extern",
    "fn",
    "for",
    "if",
    "inline",
    "linksection",
    "noalias",
    "noinline",
    "nosuspend",
    "opaque",
    "or",
    "orelse",
    "packed",
    "pub",
    "resume",
    "return",
    "struct",
    "suspend",
    "switch",
    "test",
    "threadlocal",
    "try",
    "union",
    "unreachable",
    "var",
    "volatile",
    "while",
    "true",
    "false",
    "null",
    "undefined",
    "type",
    "bool",
    "void",
    "noreturn",
    "anyerror",
    "anyopaque",
    "usize",
    "isize",
    "comptime_int",
    "comptime_float",
];

pub(crate) fn ident(name: &str) -> String {
    let primitive_int = name.len() > 1
        && (name.starts_with('u') || name.starts_with('i') || name.starts_with('f'))
        && name[1..].chars().all(|ch| ch.is_ascii_digit());

    if KEYWORDS.contains(&name) || primitive_int {
        return format!("@\"{name}\"");
    }

    return name.to_owned();
}

pub(crate) fn string_literal(value: &str) -> String {
    let mut result = String::from("\"");

    for ch in value.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            _ => result.push(ch),
        }
    }

    result.push('"');
    return result;
}

fn source_path(file: &Path, root: &Path) -> String {
    let relative = file.strip_prefix(root).unwrap_or(file);
    let normalized: PathBuf = relative
        .components()
        .filter(|part| !matches!(part, Component::CurDir))
        .collect();
    return normalized.to_string_lossy().into_owned();
}

/// Type of the field in `Where`, `Insert` and `Update`
fn value_type(field: &Field, enum_alias: Option<&str>) -> String {
    if let Some(alias) = enum_alias {
        return alias.to_owned();
    }

    return match field.field_type {
        FieldType::U8 => "u8",
        FieldType::U16 => "u16",
        FieldType::U32 => "u32",
        FieldType::U64 => "u64",
        FieldType::I8 => "i8",
        FieldType::I16 => "i16",
        FieldType::I32 => "i32",
        FieldType::I64 => "i64",
        FieldType::F32 => "f32",
        FieldType::F64 => "f64",
        FieldType::Bool => "bool",
        FieldType::String(_) | FieldType::Char(_) | FieldType::Text | FieldType::Json => {
            "[]const u8"
        }
        FieldType::DateTime => "m.Time",
        // `type: enum` always has `enum:`, checked by photonyx-models
        FieldType::Enum => "u32",
    }
    .to_owned();
}

/// An entity owns its strings, `Where` and `Insert` borrow them
fn entity_field(field: &Field, enum_alias: Option<&str>) -> (String, Option<String>) {
    let field_type = value_type(field, enum_alias);
    let default = default_literal(field);

    if field.field_type == FieldType::DateTime {
        let default = match &field.default {
            Some(Default::Now) => Some("m.current_date".to_owned()),
            _ => default,
        };

        return ("*m.DateTime".to_owned(), default);
    }

    if field_type != "[]const u8" {
        return (field_type, default);
    }

    let default = match &field.default {
        Some(_) => default.map(|text| format!(".literal({text})")),
        None => default,
    };
    return ("m.String".to_owned(), default);
}

fn default_literal(field: &Field) -> Option<String> {
    let default = match &field.default {
        Some(default) => default,
        None => {
            return if field.nullable {
                Some("null".to_owned())
            } else {
                None
            }
        }
    };

    if field.enum_ref.is_some() {
        if let Default::Str(name) = default {
            return Some(format!(".{}", ident(name)));
        }
    }

    return match default {
        Default::Int(value) => Some(value.to_string()),
        Default::Float(value) => Some(format!("{value:?}")),
        Default::Bool(value) => Some(value.to_string()),
        Default::Now => Some("m.Time.db_now".to_owned()),
        // DateTime literals can not be a Zig default value
        Default::Str(_) if field.field_type == FieldType::DateTime => None,
        Default::Str(value) => Some(string_literal(value)),
    };
}

/// Key of a dialect block: `mysql: { default: ... }`
fn has_dialect_key(field: &Field, name: &str) -> bool {
    return field.dialects.iter().any(|block| match &block.value {
        Raw::Map(entries) => entries.iter().any(|(key, _)| key == name),
        _ => false,
    });
}

/// The value is known only to the database. `null` in `Insert` skips the column.
fn is_db_default(field: &Field) -> bool {
    return field.auto
        || has_dialect_key(field, "default")
        || (field.default.is_some() && default_literal(field).is_none());
}

/// Keys that `upsert` accepts. A key of one field has the name of the field, others of the index.
fn unique_keys(table: &Table) -> Vec<(String, Vec<&Field>)> {
    let mut single: Vec<(String, Vec<&Field>)> = Vec::new();
    let mut composite: Vec<(String, Vec<&Field>)> = Vec::new();
    for index in &table.indexes {
        let fields: Vec<&Field> = index
            .columns
            .iter()
            .filter_map(|name| table.fields.iter().find(|field| &field.name == name))
            .collect();

        // The database computes the value, so it can not be given
        let is_generated = fields
            .iter()
            .any(|field| has_dialect_key(field, "generated"));

        if !(index.primary || index.unique) || is_generated {
            continue;
        }

        if let [field] = fields[..] {
            if single.iter().all(|(name, _)| name != &field.name) {
                single.push((field.name.clone(), fields));
            }
        } else {
            composite.push((index.name.clone(), fields));
        }
    }

    for (mut name, fields) in composite {
        while single.iter().any(|(taken, _)| taken == &name) {
            name.push_str("_index");
        }

        single.push((name, fields));
    }

    return single;
}

/// Name under which an enum is visible in a table file and the import path for it
fn enum_import(current_group: &str, target: &EntityRef) -> (String, String) {
    return match &target.group {
        Some(group) if group != current_group => (
            format!("{group}_{}", target.name),
            format!("../{group}/{}.zig", target.name),
        ),
        _ => (target.name.clone(), format!("{}.zig", target.name)),
    };
}

fn render_enum(out: &mut String, name: &str, value: &Enum) {
    let _ = writeln!(out, "pub const {name} = enum {{");
    for item in &value.values {
        if let Some(doc) = &item.doc {
            for line in doc.lines() {
                let _ = writeln!(out, "    /// {line}");
            }
        }

        let _ = writeln!(out, "    {},", ident(&item.name));
    }
    out.push_str("};\n");
}

fn render_table(out: &mut String, set: &ModelSet, group: &Group, name: &str, table: &Table) {
    out.push_str("const m = @import(\"photonyx\").models;\n");

    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    for field in &table.fields {
        if let Some(target) = &field.enum_ref {
            let (alias, path) = enum_import(&group.name, target);
            aliases.insert(alias, path);
        }
    }

    for (alias, path) in &aliases {
        let target_name = Path::new(path)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let _ = writeln!(out, "const {alias} = @import(\"{path}\").{target_name};");
    }

    let enum_alias = |field: &Field| {
        field
            .enum_ref
            .as_ref()
            .map(|target| enum_import(&group.name, target).0)
    };

    let _ = writeln!(out, "\npub const {name} = struct {{");
    for field in &table.fields {
        let (mut field_type, default) = entity_field(field, enum_alias(field).as_deref());
        if field.nullable {
            field_type.insert(0, '?');
        }

        match default {
            Some(default) => {
                let _ = writeln!(out, "    {}: {field_type} = {default},", ident(&field.name));
            }
            None => {
                let _ = writeln!(out, "    {}: {field_type},", ident(&field.name));
            }
        }
    }

    let field_names: Vec<String> = table
        .fields
        .iter()
        .map(|field| ident(&field.name))
        .collect();
    let _ = writeln!(out, "\n    /// For select(): hints instead of strings");
    let _ = writeln!(
        out,
        "    pub const Field = enum {{ {} }};",
        field_names.join(", ")
    );

    out.push_str("\n    /// For where(): ZLS completes fields in `.{ . }`\n");
    out.push_str("    pub const Where = struct {\n");
    for field in &table.fields {
        let mut field_type = value_type(field, enum_alias(field).as_deref());
        if field.nullable {
            field_type.insert(0, '?');
        }

        let _ = writeln!(
            out,
            "        {}: ?m.Cond({field_type}) = null,",
            ident(&field.name)
        );
    }
    out.push_str("    };\n\n");

    out.push_str("    /// For insert(): fields without a default are required\n");
    out.push_str("    pub const Insert = struct {\n");
    for field in &table.fields {
        if has_dialect_key(field, "generated") {
            continue;
        }

        let db_default = is_db_default(field);
        let mut field_type = value_type(field, enum_alias(field).as_deref());
        if field.nullable || db_default {
            field_type.insert(0, '?');
        }

        let default = if db_default {
            Some("null".to_owned())
        } else {
            default_literal(field)
        };

        let _ = write!(out, "        {}: {field_type}", ident(&field.name));
        if let Some(default) = default {
            let _ = write!(out, " = {default}");
        }

        out.push_str(",\n");
    }
    out.push_str("    };\n\n");

    out.push_str("    /// For update(): fields that are not given do not change\n");
    out.push_str("    pub const Update = struct {\n");
    for field in &table.fields {
        if has_dialect_key(field, "generated") {
            continue;
        }

        let mut field_type = value_type(field, enum_alias(field).as_deref());
        if field.nullable {
            field_type.insert(0, '?');
        }

        let _ = writeln!(
            out,
            "        {}: ?m.Set({field_type}) = null,",
            ident(&field.name)
        );
    }
    out.push_str("    };\n\n");

    let keys = unique_keys(table);
    if !keys.is_empty() {
        out.push_str("    /// For upsert(): the primary key or a unique index\n");
        out.push_str("    pub const Key = union(enum) {\n");
        for (key, fields) in &keys {
            let types: Vec<String> = fields
                .iter()
                .map(|field| value_type(field, enum_alias(field).as_deref()))
                .collect();

            if let [field_type] = &types[..] {
                let _ = writeln!(out, "        {}: {field_type},", ident(key));
                continue;
            }

            let items: Vec<String> = fields
                .iter()
                .zip(&types)
                .map(|(field, field_type)| format!("{}: {field_type}", ident(&field.name)))
                .collect();

            let _ = writeln!(
                out,
                "        {}: struct {{ {} }},",
                ident(key),
                items.join(", ")
            );
        }
        out.push_str("    };\n\n");
    }

    out.push_str("    pub const Table = m.Table(");
    let _ = write!(
        out,
        "{name}, Where, Field, Insert, Update, {}, .{{ .db = {}, .model = {}, ",
        if keys.is_empty() { "void" } else { "Key" },
        string_literal(&group.name),
        string_literal(name)
    );

    if let Some(field) = table.fields.iter().find(|field| field.auto) {
        let _ = write!(out, ".auto = {}, ", string_literal(&field.name));
    }

    out.push_str(".columns = &.{\n");

    for field in &table.fields {
        let _ = write!(
            out,
            "        .{{ .name = {}",
            string_literal(field.column_name())
        );

        if let Some(target) = &field.enum_ref {
            if let Some(Entity {
                kind: EntityKind::Enum(value),
                ..
            }) = set.find_entity(&group.name, target)
            {
                if field.field_type.is_integer() {
                    let ints: Vec<String> = value
                        .values
                        .iter()
                        .map(|item| item.int.unwrap_or(0).to_string())
                        .collect();
                    let _ = write!(out, ", .enum_int = &.{{ {} }}", ints.join(", "));
                } else {
                    let names: Vec<String> = value
                        .values
                        .iter()
                        .map(|item| string_literal(item.db_name()))
                        .collect();
                    let _ = write!(out, ", .enum_db = &.{{ {} }}", names.join(", "));
                }
            }
        }

        if is_db_default(field) {
            out.push_str(", .db_default = true");
        }

        out.push_str(" },\n");
    }

    out.push_str("    } });\n\n");

    out.push_str(
        "    // The entity is the table itself: methods are aliases of the thin generic.\n",
    );
    out.push_str("    pub const where = Table.where;\n");
    out.push_str("    pub const select = Table.select;\n");
    out.push_str("    pub const count = Table.count;\n");
    out.push_str("    pub const exists = Table.exists;\n");
    out.push_str("    pub const find = Table.find;\n");
    out.push_str("    pub const insert = Table.insert;\n");
    out.push_str("    pub const update = Table.update;\n");
    if !keys.is_empty() {
        out.push_str("    pub const upsert = Table.upsert;\n");
    }

    out.push_str("    pub const delete = Table.delete;\n");
    out.push_str("    pub const on = Table.on;\n");
    out.push_str("    pub const in = Table.in;\n\n");

    let _ = writeln!(
        out,
        "    /// Frees an entity from `first()` or `find()` (entities of `all()` are freed by the list)"
    );
    let _ = writeln!(out, "    pub fn deinit(self: *{name}) void {{");
    out.push_str("        Table.deinitEntity(self);\n");
    out.push_str("    }\n");

    out.push_str("};\n");
}

/// Relative output path --> File content
pub fn render(set: &ModelSet, root: &Path) -> BTreeMap<PathBuf, String> {
    let mut files = BTreeMap::new();

    let mut db = String::from("// GENERATED by `onyx models generate` - DO NOT EDIT\n\n");
    db.push_str("const m = @import(\"photonyx\").models;\n\n");
    let mut attach = String::new();

    for group in &set.groups {
        let _ = writeln!(db, "pub const {} = struct {{", group.name);

        // Enums first to avoid import struggle
        for pass_tables in [false, true] {
            for entity in &group.entities {
                let mut out = format!(
                    "// GENERATED from {} - DO NOT EDIT\n",
                    source_path(&entity.file, root)
                );

                match &entity.kind {
                    EntityKind::Enum(value) if !pass_tables => {
                        render_enum(&mut out, &entity.name, value)
                    }
                    EntityKind::Table(table) if pass_tables && !table.deleted => {
                        render_table(&mut out, set, group, &entity.name, table);
                        let _ =
                            writeln!(attach, "    {}.{}.Table.attach();", group.name, entity.name);
                    }
                    _ => continue,
                }

                let _ = writeln!(
                    db,
                    "    pub const {0} = @import(\"{1}/{0}.zig\").{0};",
                    entity.name, group.name
                );
                files.insert(
                    PathBuf::from(&group.name).join(format!("{}.zig", entity.name)),
                    out,
                );
            }
        }

        let _ = write!(
            db,
            r#"
    /// Outside of a transaction
    pub fn conn() *m.DatabaseConnection {{
        return .require({0});
    }}

    /// Free the result with `deinit()`: it rolls back if there was no `commit()`
    pub fn begin() m.QueryError!m.Transaction {{
        return conn().begin();
    }}
"#,
            string_literal(&group.name)
        );
        db.push_str("};\n\n");
    }

    db.push_str("/// Called by photonyx: attaches every table to the models schema below\n");
    db.push_str("pub export fn provide_models() void {\n");
    db.push_str(&attach);
    db.push_str("}\n\n");
    db.push_str("pub const schema = @embedFile(\"schema.json\");\n");
    db.push_str("pub export const models_schema: [*:0]const u8 = schema;\n");

    files.insert(PathBuf::from("db.zig"), db);
    return files;
}

#[cfg(test)]
mod tests {
    use super::*;
    use photonyx_models::{check::check, parse::parse_entity};

    fn render_item(source: &str) -> String {
        let mut errors = Vec::new();
        let entity = parse_entity(Path::new("main/Item.yml"), source, &mut errors).expect("entity");
        let mut group = Group::new_detached("main".to_owned());
        group.entities.push(entity);
        let set = ModelSet {
            groups: vec![group],
        };
        check(&set, &mut errors);
        assert!(errors.is_empty(), "{errors:#?}");

        return render(&set, Path::new(""))
            .remove(Path::new("main/Item.zig"))
            .expect("Item.zig");
    }

    #[test]
    fn entity_owns_strings() {
        let out = render_item(
            r#"
kind: table
table: items
fields:
  id:    { type: u32, auto: true }
  name:  string(8)
  note:  ?text
  state: { type: string(8), default: "a\"b" }
  hint:  { type: ?string(8), default: "" }
indexes:
  primary: [id]
"#,
        );

        assert!(out.contains("\n    name: m.String,\n"));
        assert!(out.contains("\n    note: ?m.String = null,\n"));
        assert!(out.contains("\n    state: m.String = .literal(\"a\\\"b\"),\n"));
        assert!(out.contains("\n    hint: ?m.String = .literal(\"\"),\n"));
        assert!(out.contains("        name: ?m.Cond([]const u8) = null,\n"));
        assert!(out.contains("        state: []const u8 = \"a\\\"b\",\n"));
    }

    #[test]
    fn unique_keys_for_upsert() {
        let out = render_item(
            r#"
kind: table
table: items
fields:
  id:    { type: u32, auto: true }
  shop:  { type: u32, column: shop_id }
  sku:   string(8)
  name:  string(8)
  lower: { type: ?string(8), mysql: { generated: "lower(name)" } }
indexes:
  primary: [id]
  sku:   { columns: [shop, sku], unique: true }
  name:  { columns: [name, shop], unique: true }
  title: { columns: [name], unique: true }
  again: { columns: [id], unique: true }
  shop:  [shop]
  lower: { columns: [lower], unique: true }
"#,
        );

        let key = out
            .split_once("pub const Key = union(enum) {\n")
            .and_then(|(_, rest)| rest.split_once("    };"))
            .expect("Key")
            .0;
        let keys: Vec<&str> = key.lines().map(str::trim).collect();
        assert_eq!(
            keys,
            [
                "id: u32,",
                "name: []const u8,",
                "sku: struct { shop: u32, sku: []const u8 },",
                "name_index: struct { name: []const u8, shop: u32 },",
            ]
        );
        assert!(out.contains("Update, Key, .{"));
        assert!(out.contains("    pub const upsert = Table.upsert;\n"));
    }

    #[test]
    fn no_upsert_without_unique_keys() {
        let out = render_item("kind: table\ntable: items\nfields:\n  id: u32\n");
        assert!(out.contains("Update, void, .{"));
        assert!(!out.contains("upsert"));
    }

    #[test]
    fn insert_fields_follow_database_defaults() {
        let out = render_item(
            r#"
kind: table
table: items
fields:
  id:    { type: u32, auto: true }
  name:  string(8)
  note:  ?text
  qty:   { type: i32, default: 3, column: cnt }
  at:    { type: datetime, default: now }
  fixed: { type: datetime, default: "2020-01-01 00:00:00" }
  code:  { type: string(36), mysql: { default: "uuid()" } }
  total: { type: ?i32, mysql: { generated: "cnt * 2" } }
indexes:
  primary: [id]
"#,
        );

        let insert = out
            .split_once("pub const Insert = struct {\n")
            .and_then(|(_, rest)| rest.split_once("    };"))
            .expect("Insert")
            .0;
        let fields: Vec<&str> = insert.lines().map(str::trim).collect();
        assert_eq!(
            fields,
            [
                "id: ?u32 = null,",
                "name: []const u8,",
                "note: ?[]const u8 = null,",
                "qty: i32 = 3,",
                "at: m.Time = m.Time.db_now,",
                "fixed: ?m.Time = null,",
                "code: ?[]const u8 = null,",
            ]
        );
        assert!(out.contains("    at: *m.DateTime = m.current_date,\n"));
        assert!(out.contains("    fixed: *m.DateTime,\n"));

        let update = out
            .split_once("pub const Update = struct {\n")
            .and_then(|(_, rest)| rest.split_once("    };"))
            .expect("Update")
            .0;
        assert!(update.contains("id: ?m.Set(u32) = null,"));
        assert!(update.contains("note: ?m.Set(?[]const u8) = null,"));
        assert!(update.contains("at: ?m.Set(m.Time) = null,"));
        assert!(!update.contains("total"));
        assert!(out.contains(".auto = \"id\""));
        assert!(out.contains(".{ .name = \"code\", .db_default = true }"));
        assert!(out.contains(".{ .name = \"cnt\" }"));
    }
}
