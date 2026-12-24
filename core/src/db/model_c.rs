use crate::{
    app::config::CONFIG,
    c::{c_slice, c_str, c_string},
    db::{connection::DB_CONNECTIONS, model::current_attach_context},
};
use bindings::db::{EntityDeinitFn, EntityInitFn, EntitySetAnyField, ModelMeta};
use photonyx_diag::{err, log, Context};
use std::ptr::null_mut;

#[no_mangle]
pub unsafe extern "C" fn model_attach(
    db: c_str,
    model: c_str,
    init: EntityInitFn,
    deinit: EntityDeinitFn,
    setters: *const EntitySetAnyField,
    setters_len: usize,
) -> *mut ModelMeta {
    let db = c_string(db);
    let model = c_string(model);
    let setters = c_slice(setters, setters_len);

    let result = current_attach_context(|context| {
        let context =
            context.ok_or_else(|| err!("`model_attach` must be called from `provide_models`"))?;
        let module = &context.module;
        let in_module = || format!("module `{module}`");

        let models = context
            .models
            .as_ref()
            .ok_or_else(|| err!("the module does not export `models_schema`"))
            .with_context(in_module)?;
        let meta = ModelMeta::from_runtime(models, &db, &model, init, deinit, setters)
            .with_context(in_module)?;

        let has_connection = DB_CONNECTIONS
            .get()
            .is_some_and(|store| store.find(&db).is_some());
        if !has_connection {
            let reason = if CONFIG["db"][db.as_str()].is_object() {
                "is not connected: see the error at start"
            } else {
                "is not configured in `db` of config.json"
            };

            return Err(err!("database `{db}` {reason}")).with_context(in_module);
        }

        log::debug(&format!(
            "{module}: attached model {db}.{model} (table {}, {} columns)",
            &meta.table,
            meta.fields.len()
        ));
        return Ok(meta);
    });

    match result {
        Ok(meta) => return Box::into_raw(Box::new(meta)),
        Err(error) => {
            log::error(&format!("Attach model `{db}.{model}`"), &error);
            return null_mut();
        }
    }
}
