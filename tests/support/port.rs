#![allow(dead_code)]

use std::mem;
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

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
