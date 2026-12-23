use json::JsonValue;
use photonyx_diag::{err, Error};
use photonyx_models::{check::check, ir::*, parse::parse_entity};
use photonyx_sql_shared::{
    dialect::{ColumnOptions, SqlSession},
    migrate,
    schema::*,
    DbSchema, Op, SqlDialect, Statement,
};
use std::{collections::BTreeMap, path::Path};

pub struct TestDialect;

impl SqlDialect for TestDialect {
    fn id(&self) -> &str {
        return "mysql";
    }

    fn map_type(&self, field: &Field, enum_entity: Option<&Enum>) -> Result<ColumnType, Error> {
        let int = |size: IntSize, unsigned: bool| ColumnType::Int { size, unsigned };
        return Ok(match field.field_type {
            FieldType::U8 => int(IntSize::Tiny, true),
            FieldType::U16 => int(IntSize::Small, true),
            FieldType::U32 => int(IntSize::Normal, true),
            FieldType::U64 => int(IntSize::Big, true),
            FieldType::I8 => int(IntSize::Tiny, false),
            FieldType::I16 => int(IntSize::Small, false),
            FieldType::I32 => int(IntSize::Normal, false),
            FieldType::I64 => int(IntSize::Big, false),
            FieldType::F32 => ColumnType::Float,
            FieldType::F64 => ColumnType::Double,
            FieldType::Bool => ColumnType::Bool,
            FieldType::String(size) => ColumnType::Varchar(size),
            FieldType::Char(size) => ColumnType::Char(size),
            FieldType::Text => ColumnType::Text,
            FieldType::DateTime => ColumnType::DateTime,
            FieldType::Json => ColumnType::Json,
            FieldType::Enum => ColumnType::Enum(
                enum_entity
                    .ok_or("no enum")?
                    .values
                    .iter()
                    .map(|value| value.db_name().to_owned())
                    .collect(),
            ),
        });
    }

    fn column_options(&self, field: &Field) -> Result<ColumnOptions, Error> {
        let mut block = block_strings(&field.dialects);
        return Ok(ColumnOptions {
            collation: block.remove("collation"),
            default: block.remove("default"),
            generated: None,
        });
    }

    fn index_using(&self, index: &Index) -> Result<Option<String>, Error> {
        return Ok(block_strings(&index.dialects).remove("using"));
    }

    fn table_options(
        &self,
        table: &Table,
        defaults: &[DialectBlock],
    ) -> Result<BTreeMap<String, String>, Error> {
        let mut result = block_strings(defaults);
        result.extend(block_strings(&table.dialects));
        return Ok(result);
    }

    fn render(&self, ops: &[Op]) -> Vec<Statement> {
        return ops
            .iter()
            .enumerate()
            .map(|(op_idx, item)| Statement {
                sql: describe(item),
                op_idx,
            })
            .collect();
    }

    fn transactional_ddl(&self) -> bool {
        return false;
    }

    fn connect(&self, _raw_config: &JsonValue) -> Result<Box<dyn SqlSession>, Error> {
        return Err(err!("no database"));
    }

    fn introspect(&self, _session: &mut dyn SqlSession) -> Result<DbSchema, Error> {
        return Err(err!("no database"));
    }

    fn table_exists(&self, session: &mut dyn SqlSession, table: &str) -> Result<bool, Error> {
        let rows = session.query(
            "TABLE EXISTS ?",
            &[photonyx_sql_shared::dialect::SqlValue::Str(
                table.to_owned(),
            )],
        )?;
        return Ok(!rows.is_empty());
    }

    fn import_table_options(
        &self,
        options: &BTreeMap<String, String>,
        defaults: &[DialectBlock],
    ) -> Result<BTreeMap<String, String>, Error> {
        let base = block_strings(defaults);
        return Ok(options
            .iter()
            .filter(|(key, value)| base.get(*key) != Some(*value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect());
    }

    fn lock(&self, _session: &mut dyn SqlSession) -> Result<(), Error> {
        return Ok(());
    }

    fn comment_end(&self, chars: &[char], at: usize) -> Option<usize> {
        return (chars[at] == '-' && chars.get(at + 1) == Some(&'-'))
            .then(|| migrate::line_end(chars, at));
    }

    fn quoted_end(&self, chars: &[char], at: usize, _before: &str) -> Option<usize> {
        return (chars[at] == '\'').then(|| migrate::quote_end(chars, at, false));
    }
}

// The yml parser knows only real dialect names, hence `mysql`
pub fn block_strings(blocks: &[DialectBlock]) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for block in blocks.iter().filter(|block| block.dialect == "mysql") {
        if let Raw::Map(entries) = &block.value {
            for (key, value) in entries {
                if let Raw::Str(value) = value {
                    result.insert(key.clone(), value.clone());
                }
            }
        }
    }

    return result;
}

pub fn describe(op: &Op) -> String {
    return match op {
        Op::CreateTable(table) => {
            let fks: Vec<&str> = table
                .foreign_keys
                .iter()
                .map(|fk| fk.name.as_str())
                .collect();
            format!("create {} [{}]", table.name, fks.join(","))
        }
        Op::DropTable { table } => format!("drop {table}"),
        Op::AddColumn {
            table,
            column,
            after,
        } => format!(
            "add_column {table}.{} after {}",
            column.name,
            after.as_deref().unwrap_or("-")
        ),
        Op::DropColumn { table, column } => format!("drop_column {table}.{column}"),
        Op::ModifyColumn { table, to, .. } => format!("modify_column {table}.{}", to.name),
        Op::AddPrimaryKey { table, columns } => format!("add_pk {table}({})", columns.join(",")),
        Op::DropPrimaryKey { table } => format!("drop_pk {table}"),
        Op::AddIndex { table, index } => format!("add_index {table}.{}", index.name),
        Op::DropIndex { table, index } => format!("drop_index {table}.{index}"),
        Op::AddForeignKey { table, fk } => format!("add_fk {table}.{}", fk.name),
        Op::DropForeignKey { table, name } => format!("drop_fk {table}.{name}"),
        Op::AlterTableOptions { table, .. } => format!("options {table}"),
        Op::CreateEnumType { name, values } => format!("create_type {name}({})", values.join(",")),
        Op::AddEnumValues { name, to, .. } => format!("add_values {name}({})", to.join(",")),
        Op::RecreateEnumType {
            name, to, columns, ..
        } => format!(
            "recreate_type {name}({}) [{}]",
            to.join(","),
            columns
                .iter()
                .map(|(table, column)| format!("{table}.{}", column.name))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Op::DropEnumType { name } => format!("drop_type {name}"),
        Op::SetUpdateNow { table, columns } => format!("update_now {table}({})", columns.join(",")),
        Op::CreateUpdateNowFunction => "create_update_now_function".to_owned(),
        Op::DropUpdateNowFunction => "drop_update_now_function".to_owned(),
    };
}

pub fn models(files: &[(&str, &str)]) -> ModelSet {
    let mut errors = Vec::new();
    let mut entities = Vec::new();
    for (name, source) in files {
        let path = Path::new("main").join(format!("{name}.yml"));
        entities.push(parse_entity(&path, source, &mut errors).expect("entity"));
    }

    entities.sort_by(|a, b| a.name.cmp(&b.name));
    let set = ModelSet {
        groups: vec![Group {
            name: "main".to_owned(),
            dir: "main".into(),
            entities,
        }],
    };
    check(&set, &mut errors);
    assert!(errors.is_empty(), "model errors: {errors:#?}");
    return set;
}
