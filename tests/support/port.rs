#![allow(dead_code)]

use ashyo::config::{Kind, Provider};
use ashyo::runtime::Runtime;

use super::http::synthetic_port;

pub fn point_at_loopback(provider: &mut Provider, port: u16, issuer: Option<u16>) {
    "127.0.0.1".clone_into(&mut provider.address);
    provider.port = Some(port.into());
    provider.ssl = false;
    if let Some(issuer) = issuer {
        for endpoint in provider.endpoints.iter_mut().filter(|endpoint| endpoint.host.is_some()) {
            endpoint.host = Some(format!("127.0.0.1:{issuer}"));
        }
    }
}

pub fn offline(runtime: Runtime) -> Runtime {
    let config = runtime.config();
    for preset in &config.connection_presets {
        let named = preset.address.is_some() || preset.port.is_some() || preset.base_url.is_some();
        assert!(!named, "the {} preset names an endpoint past the closed port", preset.name);
    }
    let defaults = config.defaults.overrides(Kind::Connection).cloned().unwrap_or_default();
    for key in ["address", "port", "base_url"] {
        assert!(!defaults.contains_key(key), "the default connection names its {key} past the closed port");
    }
    runtime
}

pub fn closed_port() -> u16 {
    synthetic_port()
}
