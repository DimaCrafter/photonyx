use bindings::c::Slice;
use photonyx_diag::{log, Error};

pub(crate) unsafe fn log_text(text: &Slice<u8>) -> String {
    return log::escape(&String::from_utf8_lossy(text.as_slice()));
}

/// `chain` goes from the outer link to the message
pub(crate) unsafe fn module_error(
    module: &Slice<u8>,
    chain: &Slice<Slice<u8>>,
    details: &Slice<Slice<u8>>,
) -> Error {
    let mut error = match chain.as_slice().split_last() {
        Some((message, links)) => links
            .iter()
            .rev()
            .fold(Error::new(log_text(message)), |error, link| {
                error.context(log_text(link))
            }),
        None => Error::new("unknown error"),
    };

    for line in details.as_slice() {
        error = error.detail(log_text(line));
    }

    let module = log_text(module);
    if module.is_empty() {
        return error;
    }

    return error.context(format!("module `{module}`"));
}

/// `module` is the name passed to `init_module` (can be empty).
#[no_mangle]
pub unsafe extern "C" fn log_write(module: Slice<u8>, level: u8, text: Slice<u8>) {
    let module = log_text(&module);
    let mut text = log_text(&text);
    if !module.is_empty() {
        text = format!("{module}: {text}");
    }

    match level {
        0 => log::debug(&text),
        1 => log::info(&text),
        2 => log::ok(&text),
        3 => log::warning(&text),
        _ => log::error_text(&text),
    }
}

/// `chain`: links from outer to inner, the last one is the message.
/// All strings are copied.
#[no_mangle]
pub unsafe extern "C" fn log_error(
    module: Slice<u8>,
    headline: Slice<u8>,
    chain: Slice<Slice<u8>>,
    details: Slice<Slice<u8>>,
) {
    log::error(
        &log_text(&headline),
        &module_error(&module, &chain, &details),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_is_the_first_link() {
        let chain = vec!["prices.json".into(), "unknown currency `X`".into()];
        let details = vec!["HINT: use\x1B ISO 4217".into()];
        let error = unsafe {
            module_error(
                &"shop".into(),
                &Slice::for_vec(&chain),
                &Slice::for_vec(&details),
            )
        };

        assert_eq!(
            error.to_string(),
            "module `shop`: prices.json: unknown currency `X`"
        );
        assert_eq!(error.details(), ["HINT: use\\u{1b} ISO 4217"]);
    }

    #[test]
    fn empty_module_and_chain() {
        let error = unsafe { module_error(&Slice::null(), &Slice::null(), &Slice::null()) };
        assert_eq!(error.to_string(), "unknown error");
    }
}
