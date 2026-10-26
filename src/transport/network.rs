use std::io::Read;

use super::{Request, Result, Stop};

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub trait Network: Send + Sync {
    fn call(&self, request: &Request, stop: &Stop) -> Result<Response>;

    fn stream(&self, request: &Request, stop: &Stop) -> Result<Box<dyn Read + Send>>;
}
