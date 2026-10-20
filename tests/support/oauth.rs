#![allow(dead_code)]

use std::io;
use std::time::Duration;

use ashyo::auth::{Http, Issuer, Oauth, OauthClient, Store};
use ashyo::chat::Source;
use ashyo::config::{Backend, EndpointIntent, builtin};
use ashyo::provider::codex;
use ashyo::transport::{self, ContentType, Listener, Network, Request, Stop};

use super::codex_support::ACCOUNT;
use super::http::Routes;

pub const CLIENT: OauthClient =
    OauthClient { callback_ports: &[0], device_poll_floor: Duration::from_millis(10), ..codex::OAUTH_CLIENT };

impl Http for Routes {
    fn post(
        &self,
        url: &str,
        (_, body): (ContentType, &str),
        timeout: Duration,
        stop: &Stop,
    ) -> transport::Result<(u16, String)> {
        let mut request =
            Request::new(&Backend::default(), "Issuer", url, Vec::new(), body.to_owned(), |_| String::new());
        request.read_timeout = timeout;
        let response = self.call(&request, stop)?;
        Ok((response.status, response.body))
    }

    fn listen(&self, ports: &[u16]) -> io::Result<Box<dyn Listener>> {
        Network::listen(self, ports)
    }
}

pub fn oauth<'a>(routes: &'a Routes, store: &'a Store, source: &'a Source) -> Oauth<'a> {
    let provider = builtin::provider(codex::KEY);
    let url = |intent| provider.endpoint_url(intent).unwrap();
    let issuer = Issuer {
        authorize: url(EndpointIntent::Authorize),
        token: url(EndpointIntent::Token),
        revoke: url(EndpointIntent::Revoke),
        device_user_code: url(EndpointIntent::DeviceUserCode),
        device_token: url(EndpointIntent::DeviceToken),
    };
    Oauth { client: &CLIENT, issuer, http: routes, store, provider: codex::KEY, account: ACCOUNT, source }
}
