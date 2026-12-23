mod error;
pub mod log;

pub use error::{Context, Error};

#[macro_export]
macro_rules! err {
	($($arg:tt)*) => {
		$crate::Error::new(::std::format!($($arg)*))
	};
}
