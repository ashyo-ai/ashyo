#![allow(dead_code)]

use std::mem;
use std::net::Ipv4Addr;
use std::os::fd::{FromRawFd, OwnedFd};

use ashyo::config::{Kind, Provider};
use ashyo::runtime::Runtime;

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
    let port = closed_port();
    for mut provider in runtime.config().providers {
        point_at_loopback(&mut provider, port, Some(port));
        runtime.set_provider(provider);
    }
    let config = runtime.config();
    let closed = format!("127.0.0.1:{port}");
    for provider in &config.providers {
        for endpoint in &provider.endpoints {
            let url = provider.url(&provider.field("address"), &provider.field("port"), endpoint);
            let reached = url.split_once("://").map_or("", |(_, rest)| rest.split('/').next().unwrap_or(""));
            assert_eq!(reached, closed, "{} reaches past the closed port at {url}", provider.key.name());
        }
    }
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
    let (port, socket) = closed_socket();
    mem::forget(socket);
    port
}

fn closed_socket() -> (u16, OwnedFd) {
    let mut address = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr { s_addr: u32::from(Ipv4Addr::LOCALHOST).to_be() },
        sin_zero: [0; 8],
    };
    let mut length = mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
    let socket = unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(socket >= 0);
        assert_eq!(libc::bind(socket, (&raw const address).cast(), length), 0);
        assert_eq!(libc::getsockname(socket, (&raw mut address).cast(), &raw mut length), 0);
        OwnedFd::from_raw_fd(socket)
    };
    (u16::from_be(address.sin_port), socket)
}
