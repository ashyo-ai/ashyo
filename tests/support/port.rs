#![allow(dead_code)]

use std::mem;
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use ashyo::runtime::Runtime;

pub fn offline(runtime: Runtime) -> Runtime {
    let port = closed_port();
    let remote = runtime.config().providers.into_iter().filter(|provider| provider.address != "127.0.0.1");
    for mut provider in remote {
        provider.address = "127.0.0.1".to_owned();
        provider.port = Some(port.into());
        provider.ssl = false;
        for endpoint in provider.endpoints.iter_mut().filter(|endpoint| endpoint.host.is_some()) {
            endpoint.host = Some(format!("127.0.0.1:{port}"));
        }
        runtime.set_provider(provider);
    }
    for provider in runtime.config().providers {
        for endpoint in &provider.endpoints {
            let url = provider.url(&provider.field("address"), &provider.field("port"), endpoint);
            let host = url.split_once("://").map_or("", |(_, rest)| rest.split([':', '/']).next().unwrap_or(""));
            assert_eq!(host, "127.0.0.1", "{} reaches past the loopback at {url}", provider.key.name());
        }
    }
    runtime
}

pub fn closed_port() -> u16 {
    let (port, socket) = closed_socket();
    mem::forget(socket);
    port
}

pub fn closed_socket() -> (u16, OwnedFd) {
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
        assert_eq!(libc::getsockname(socket, (&raw mut address).cast(), &mut length), 0);
        OwnedFd::from_raw_fd(socket)
    };
    (u16::from_be(address.sin_port), socket)
}

pub fn listen(socket: OwnedFd) -> TcpListener {
    assert_eq!(unsafe { libc::listen(socket.as_raw_fd(), 128) }, 0);
    TcpListener::from(socket)
}
