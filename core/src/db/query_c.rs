use crate::c::{c_deinit, c_init};
use bindings::{
    c::Slice,
    db::{
        DatabaseConnection, EntityHandle, EntityList, FieldInput, InsertErrorKind, ModelMeta,
        QueryBuilder,
    },
};
use json::JsonValue;
use photonyx_diag::log;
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

#[no_mangle]
pub unsafe extern "C" fn db_connection_exec_first(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    query: &Box<dyn QueryBuilder>,
) -> EntityHandle {
    let query_any = query.build();
    match conn.exec_first(model, query_any) {
        Ok(value_opt) => match value_opt {
            Some(value) => return value,
            None => return null_mut(),
        },
        Err(error) => {
            log::error(&format!("Query `{}.{}`", &model.db, &model.name), &error);
            return null_mut();
        }
    };
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_exec_all(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    query: &Box<dyn QueryBuilder>,
) -> *mut EntityList {
    let query_any = query.build();
    match conn.exec_all(model, query_any) {
        Ok(result) => {
            return c_init(|| result);
        }
        Err(error) => {
            log::error(&format!("Query `{}.{}`", &model.db, &model.name), &error);
            return c_init(|| model.init_entity_list());
        }
    };
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_count(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    conditions: &JsonValue,
) -> u32 {
    let mut query = conn.new_query(&model.table);
    query.count(conditions);

    let query_any = query.build();
    let res = match conn.exec_value(query_any) {
        Ok(res) => res,
        Err(error) => {
            // todo: propagate errors
            log::error(&format!("Query `{}.{}`", &model.db, &model.name), &error);
            return 0;
        }
    };

    let value_any = match res {
        Some(value_any) => value_any,
        None => return 0,
    };

    if let Some(value) = value_any.downcast_ref::<i64>() {
        return *value as u32;
    }

    if let Some(value) = value_any.downcast_ref::<u64>() {
        return *value as u32;
    }

    return 0;
}

#[no_mangle]
pub unsafe extern "C" fn db_connection_exists(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    conditions: &JsonValue,
) -> bool {
    let mut query = conn.new_query(&model.table);
    query.select_raw("1");
    query.query(conditions);

    let query_any = query.build();
    match conn.exec_value(query_any) {
        Ok(res) => {
            return res.is_some();
        }
        Err(error) => {
            // todo: propagate errors
            log::error(&format!("Query `{}.{}`", &model.db, &model.name), &error);
            return false;
        }
    }
}

/// Returns `0` or `InsertErrorKind`
#[no_mangle]
pub unsafe extern "C" fn db_connection_insert(
    conn: &mut Box<dyn DatabaseConnection>,
    model: &ModelMeta,
    fields: &Slice<FieldInput>,
    id: &mut u64,
) -> u8 {
    match conn.insert(model, fields.as_slice()) {
        Ok(value) => {
            *id = value;
            return 0;
        }
        Err(failure) => {
            let headline = format!("Insert `{}.{}`", &model.db, &model.name);
            match failure.kind {
                InsertErrorKind::Duplicate | InsertErrorKind::ForeignKey => {
                    log::warning_error(&headline, &failure.error)
                }
                InsertErrorKind::Other => log::error(&headline, &failure.error),
            }

            return failure.kind as u8;
        }
    }
}
