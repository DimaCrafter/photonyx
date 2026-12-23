use json::JsonValue;
use photonyx_diag::Error;

pub trait SessionStoreMeta: Sync + Send {
    fn get_id(&self) -> String;
    fn new_impl(&self, arg: &str) -> Result<Box<dyn SessionStoreImpl>, Error>;
}

pub trait SessionStoreImpl: Sync + Send {
    /// Stores a new session, returns its id
    fn create(&self, data: &JsonValue, expires: u64) -> Result<u64, Error>;
    /// Returns data of a session that exists and has not expired
    fn load(&self, id: u64) -> Result<Option<JsonValue>, Error>;
    fn update(&self, id: u64, data: &JsonValue, expires: u64) -> Result<(), Error>;
    fn destroy(&self, id: u64) -> Result<(), Error>;
}
