use crate::c::{c_deinit, c_init};
use bindings::{
    c::Slice,
    db::{
        DatabaseConnection, EntityHandle, EntityList, FieldInput, FieldValue, ModelMeta,
        QueryBuilder, QueryError, QueryErrorKind, SqlCell, SqlRows,
    },
};
use json::JsonValue;
use photonyx_diag::{err, log, Error};
use std::ptr::null_mut;

#[no_mangle]
pub extern "C" fn query_builder_select(
    query: &mut Box<dyn QueryBuilder>,
    projection: &Slice<Slice<u8>>,
) {
    query.select(projection);
}

#[no_mangle]
pub extern "C" fn query_builder_where(query: &mut Box<dyn QueryBuilder>, conditions: &JsonValue) {
    query.query(conditions);
}

#[no_mangle]
pub extern "C" fn query_builder_limit(query: &mut Box<dyn QueryBuilder>, offset: u32, length: u32) {
    query.limit(offset, length);
}

#[no_mangle]
pub unsafe extern "C" fn query_builder_deinit(query_ptr: *mut Box<dyn QueryBuilder>) {
    c_deinit(query_ptr);
}

#[no_mangle]
pub extern "C" fn query_builder_debug(query: &mut Box<dyn QueryBuilder>) {
    query.debug();
}

/// Returns `false` if the driver does not support it
#[no_mangle]
pub unsafe extern "C" fn query_builder_order_by(
    query: &mut Box<dyn QueryBuilder>,
    column: &Slice<u8>,
    descending: bool,
) -> bool {
    return log_builder_error(query.order_by(column.as_str_unchecked(), descending));
}

/// Returns `false` if the driver does not support it
#[no_mangle]
pub extern "C" fn query_builder_for_update(query: &mut Box<dyn QueryBuilder>) -> bool {
    return log_builder_error(query.for_update());
}

fn log_builder_error(result: Result<(), Error>) -> bool {
    if let Err(error) = &result {
        log::error("Build query", error);
    }

    return result.is_ok();
}

/// Writes the value to `out` and returns `0`, or logs the error and returns its `QueryErrorKind`
unsafe fn finish<T>(
    result: Result<T, QueryError>,
    out: *mut T,
    headline: impl FnOnce() -> String,
) -> u8 {
    match result {
        Ok(value) => {
            out.write(value);
            return 0;
        }
        Err(failure) => {
            match failure.kind {
                QueryErrorKind::Duplicate | QueryErrorKind::ForeignKey => {
                    log::warning_error(&headline(), &failure.error)
                }
                QueryErrorKind::Other | QueryErrorKind::ConnectionLost => {
                    log::error(&headline(), &failure.error)
                }
            }

            return failure.kind as u8;
        }
    }
}

fn headline<'a>(action: &'a str, model: &'a ModelMeta) -> impl FnOnce() -> String + 'a {
    return move || format!("{action} `{}.{}`", &model.db, &model.name);
}

/// `out` is null if there are no rows
#[no_mangle]
pub unsafe extern "C" fn db_connection_exec_first(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    query: &Box<dyn QueryBuilder>,
    out: *mut EntityHandle,
) -> u8 {
    let result = conn
        .exec_first(model, query.build())
        .map(|value| value.unwrap_or(null_mut()));
    return finish(result, out, headline("Query", model));
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_exec_all(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    query: &Box<dyn QueryBuilder>,
    out: *mut *mut EntityList,
) -> u8 {
    let result = conn
        .exec_all(model, query.build())
        .map(|list| c_init(|| list));
    return finish(result, out, headline("Query", model));
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_count(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    conditions: &JsonValue,
    out: *mut u32,
) -> u8 {
    let mut query = conn.new_query(&model.table);
    query.count(conditions);

    let result = conn.exec_value(query.build()).map(|value| {
        let value = match value {
            Some(value) => value,
            None => return 0,
        };

        if let Some(number) = value.downcast_ref::<i64>() {
            return *number as u32;
        }

        return value
            .downcast_ref::<u64>()
            .map_or(0, |number| *number as u32);
    });
    return finish(result, out, headline("Query", model));
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_exists(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    conditions: &JsonValue,
    out: *mut bool,
) -> u8 {
    let mut query = conn.new_query(&model.table);
    query.select_raw("1");
    query.query(conditions);

    let result = conn.exec_value(query.build()).map(|value| value.is_some());
    return finish(result, out, headline("Query", model));
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_insert(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    fields: &Slice<FieldInput>,
    id: *mut u64,
) -> u8 {
    let result = conn.insert(model, fields.as_slice());
    return finish(result, id, headline("Insert", model));
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_update(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    fields: &Slice<FieldInput>,
    conditions: &JsonValue,
    count: *mut u64,
) -> u8 {
    let fields = fields.as_slice();
    let result = check_conditions(conditions).and_then(|_| {
        if fields.is_empty() {
            return Err(err!("no fields to change").into());
        }

        return conn.update(model, fields, conditions);
    });
    return finish(result, count, headline("Update", model));
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_upsert(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    key: &Slice<FieldInput>,
    changes: &Slice<FieldInput>,
) -> u8 {
    let mut done = ();
    let result = check_key(key.as_slice(), changes.as_slice())
        .and_then(|_| conn.upsert(model, key.as_slice(), changes.as_slice()));
    return finish(result, &mut done, headline("Upsert", model));
}

fn check_key(key: &[FieldInput], changes: &[FieldInput]) -> Result<(), QueryError> {
    if key.is_empty() {
        return Err(err!("no key fields").into());
    }

    if key.iter().any(|item| matches!(item.value, FieldValue::Now)) {
        return Err(err!("the current time of the database can not be a key").into());
    }

    if changes
        .iter()
        .any(|change| key.iter().any(|item| item.index == change.index))
    {
        return Err(err!("a field of the key can not be changed").into());
    }

    return Ok(());
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_delete(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    conditions: &JsonValue,
    count: *mut u64,
) -> u8 {
    let result = check_conditions(conditions).and_then(|_| conn.delete(model, conditions));
    return finish(result, count, headline("Delete", model));
}

fn check_conditions(conditions: &JsonValue) -> Result<(), QueryError> {
    if conditions.is_object() && !conditions.is_empty() {
        return Ok(());
    }

    return Err(err!("no conditions: this would affect the whole table").into());
}

/// Free the transaction with `db_transaction_deinit`
#[no_mangle]
pub unsafe extern "C" fn db_connection_begin(
    conn: &mut Box<dyn DatabaseConnection>,
    out: *mut *mut Box<dyn DatabaseConnection>,
) -> u8 {
    let result = conn.begin().map(|transaction| c_init(|| transaction));
    return finish(result, out, || "Begin a transaction".to_owned());
}

#[no_mangle]
pub unsafe extern "C" fn db_transaction_commit(conn: &mut Box<dyn DatabaseConnection>) -> u8 {
    let mut done = ();
    return finish(conn.commit(), &mut done, || {
        "Commit a transaction".to_owned()
    });
}

/// Rolls back if there was no commit
#[no_mangle]
pub unsafe extern "C" fn db_transaction_deinit(conn: *mut Box<dyn DatabaseConnection>) {
    c_deinit(conn);
}

/// Free the rows with `sql_rows_deinit`
#[no_mangle]
pub unsafe extern "C" fn db_connection_sql(
    conn: &mut Box<dyn DatabaseConnection>,
    sql: &Slice<u8>,
    params: &Slice<FieldValue>,
    out: *mut *mut SqlRows,
) -> u8 {
    let result = conn
        .sql(sql.as_str_unchecked(), params.as_slice())
        .map(|rows| c_init(|| rows));
    return finish(result, out, || "Run an SQL query".to_owned());
}

#[no_mangle]
pub extern "C" fn sql_rows_len(rows: &SqlRows) -> usize {
    if rows.columns.is_empty() {
        return 0;
    }

    return rows.cells.len() / rows.columns.len();
}

/// Returns `-1` if there is no such column
#[no_mangle]
pub unsafe extern "C" fn sql_rows_column(rows: &SqlRows, name: &Slice<u8>) -> isize {
    let name = name.as_str_unchecked();
    return rows
        .columns
        .iter()
        .position(|column| column == name)
        .map_or(-1, |index| index as isize);
}

/// A string in `out` points into `rows`
#[no_mangle]
pub unsafe extern "C" fn sql_rows_get(
    rows: &SqlRows,
    row: usize,
    column: usize,
    out: *mut FieldValue,
) {
    out.write(match &rows.cells[row * rows.columns.len() + column] {
        SqlCell::Null => FieldValue::Null,
        SqlCell::Int(value) => FieldValue::Int(*value),
        SqlCell::UInt(value) => FieldValue::UInt(*value),
        SqlCell::Float(value) => FieldValue::Float(*value),
        SqlCell::Bytes(value) => FieldValue::Str(Slice::for_vec(value)),
        SqlCell::DateTime(value) => FieldValue::DateTime(*value),
    });
}

#[no_mangle]
pub unsafe extern "C" fn sql_rows_deinit(rows: *mut SqlRows) {
    c_deinit(rows);
}
