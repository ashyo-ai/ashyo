use std::io::{self, Read};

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

    fn listen(&self, ports: &[u16]) -> io::Result<Box<dyn Listener>>;
}

pub trait Listener: Send {
    fn port(&self) -> u16;

    fn accept(&self) -> Option<Box<dyn Arrival>>;
}

pub trait Arrival: Send {
    fn target(&mut self) -> Option<String>;

    fn reply(self: Box<Self>, status: u16, text: &str);
}
