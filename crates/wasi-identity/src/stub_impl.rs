use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::Result;
use futures::FutureExt;
use omnia_core::{Connect, FromEnv};

use crate::resource::{AccessToken, FutureResult, Identity};
use crate::{Error, IdentityClient};

const DEFAULT: &str = "default";

const TOKEN: &str = "stub-token";

/// The identities an [`IdentityStub`] serves.
#[derive(Clone, Debug, FromEnv)]
pub struct StubOptions {
    /// The identities served (`IDENTITY_NAMES`, comma-separated, default: `default`).
    #[env(from = "IDENTITY_NAMES", default = "default", with = omnia_core::env::list)]
    pub names: Vec<String>,
}

/// Credential-free `omnia:identity` backend issuing a fixed token per identity.
///
/// For tests and local development where no identity provider is available;
/// production deployments use `IdentityDefault` (the `oauth` feature) or a
/// backend crate.
///
/// It serves the identities its [`StubOptions`] name and refuses every other
/// name with [`Error::NotFound`]. The `default` identity's token is
/// `stub-token`, and any other identity's is `stub-token:<name>`, so each
/// identity's token is distinct. Every token lasts an hour.
#[derive(Debug, Clone)]
pub struct IdentityStub {
    names: Arc<BTreeSet<String>>,
}

impl Default for IdentityStub {
    fn default() -> Self {
        Self::new(StubOptions::default())
    }
}

impl IdentityStub {
    fn new(options: StubOptions) -> Self {
        Self {
            names: Arc::new(options.names.into_iter().collect()),
        }
    }
}

impl Connect for IdentityStub {
    type ConnectOptions = StubOptions;

    fn connect_with(
        options: Self::ConnectOptions,
    ) -> impl std::future::Future<Output = Result<Self>> {
        std::future::ready(Ok(Self::new(options)))
    }
}

impl IdentityClient for IdentityStub {
    fn get_identity(&self, name: String) -> FutureResult<Arc<dyn Identity>> {
        let served = self.names.contains(&name);
        async move {
            anyhow::ensure!(served, Error::NotFound(format!("identity `{name}` is not declared")));
            let token = if name == DEFAULT { TOKEN.to_owned() } else { format!("{TOKEN}:{name}") };
            Ok(Arc::new(StubIdentity { token }) as Arc<dyn Identity>)
        }
        .boxed()
    }
}

#[derive(Debug)]
struct StubIdentity {
    token: String,
}

impl Identity for StubIdentity {
    fn get_token(&self, _scopes: Vec<String>) -> FutureResult<AccessToken> {
        let token = self.token.clone();
        async move {
            Ok(AccessToken {
                token,
                expires_in: 3600,
            })
        }
        .boxed()
    }
}
