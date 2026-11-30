use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, ensure};
use futures::FutureExt;
use futures::lock::Mutex;
use oauth2::basic::{BasicClient, BasicTokenType};
use oauth2::http::{self, StatusCode};
use oauth2::reqwest::{self, redirect};
use oauth2::{
    ClientId, ClientSecret, EmptyExtraTokenFields, EndpointNotSet, EndpointSet, HttpRequest,
    HttpResponse, RequestTokenError, Scope, StandardTokenResponse, TokenResponse as _, TokenUrl,
};
use omnia_core::{Connect, FromEnv};
use tracing::instrument;

use crate::resource::{AccessToken, FutureResult, Identity};
use crate::{Error, IdentityClient};

#[derive(Clone, FromEnv)]
#[env(validate = Self::validate)]
pub struct ConnectOptions {
    #[env(from = "IDENTITY_CLIENT_ID")]
    pub client_id: String,
    #[env(from = "IDENTITY_CLIENT_SECRET")]
    pub client_secret: String,
    #[env(from = "IDENTITY_TOKEN_URL")]
    pub token_url: String,
    #[env(from = "IDENTITY_REQUEST_TIMEOUT_MS", default = "10000", with = omnia_core::env::millis)]
    pub request_timeout: Duration,
}

impl ConnectOptions {
    fn validate(&self) -> Result<()> {
        ensure!(!self.request_timeout.is_zero(), "IDENTITY_REQUEST_TIMEOUT_MS must be at least 1");
        self.token_url()?;
        Ok(())
    }

    fn token_url(&self) -> Result<TokenUrl> {
        let url = TokenUrl::new(self.token_url.clone())
            .with_context(|| format!("IDENTITY_TOKEN_URL `{}` is not a URL", self.token_url))?;
        ensure!(
            matches!(url.url().scheme(), "http" | "https"),
            "IDENTITY_TOKEN_URL `{}` is not an http or https URL",
            self.token_url
        );
        Ok(url)
    }
}

// Manual impl so the client secret can never leak through `Debug`-recording
// sinks (`#[instrument]` records arguments via `Debug` by default).
impl fmt::Debug for ConnectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("token_url", &self.token_url)
            .field("request_timeout", &self.request_timeout)
            .finish()
    }
}

/// The `OAuth` 2.0 client-credentials backend for `omnia:identity`.
///
/// Its one set of client credentials is the identity `default`, and it
/// refuses every other name with [`Error::NotFound`].
///
/// - It caches a token per set of scopes, and reports the time a cached token
///   has left.
/// - An issuer that states no expiry is taken to issue tokens that last an
///   hour.
/// - A token request may take `IDENTITY_REQUEST_TIMEOUT_MS`, 10 seconds by
///   default.
/// - A request that fails to reach the issuer or times out, and one the
///   issuer answers `408`, `429`, or `5xx`, fails with
///   [`Error::Unavailable`]. Every other failure, an `OAuth` 2.0 refusal
///   included, is `other`.
#[derive(Debug, Clone)]
pub struct IdentityDefault {
    token_manager: TokenManager,
}

impl Connect for IdentityDefault {
    type ConnectOptions = ConnectOptions;

    #[instrument]
    async fn connect_with(options: Self::ConnectOptions) -> Result<Self> {
        options.validate()?;
        let token_manager = TokenManager::new(&options)?;
        Ok(Self { token_manager })
    }
}

impl IdentityClient for IdentityDefault {
    fn get_identity(&self, name: String) -> FutureResult<Arc<dyn Identity>> {
        tracing::debug!("getting identity `{name}`");
        let token_manager = self.token_manager.clone();
        async move {
            anyhow::ensure!(
                name == "default",
                Error::NotFound(format!("identity `{name}` is not declared"))
            );
            Ok(Arc::new(token_manager) as Arc<dyn Identity>)
        }
        .boxed()
    }
}

type OAuthClient =
    BasicClient<EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

#[derive(Debug, Clone)]
struct TokenManager {
    oauth: Arc<OAuthClient>,
    http: reqwest::Client,
    // keyed by normalized scopes: a token minted for one scope set is never
    // handed out for another
    cache: Arc<Mutex<HashMap<Vec<String>, CachedToken>>>,
}

// connecting takes the smaller of this and the request timeout, so a dead
// address the issuer's name resolves to gives way to the next in time
const MAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

impl TokenManager {
    fn new(options: &ConnectOptions) -> Result<Self> {
        let oauth = BasicClient::new(ClientId::new(options.client_id.clone()))
            .set_client_secret(ClientSecret::new(options.client_secret.clone()))
            .set_token_uri(options.token_url()?);
        let http = reqwest::ClientBuilder::new()
            .redirect(redirect::Policy::none())
            .connect_timeout(options.request_timeout.min(MAX_CONNECT_TIMEOUT))
            .timeout(options.request_timeout)
            .build()?;

        Ok(Self {
            oauth: Arc::new(oauth),
            http,
            cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    async fn token(&self, scopes: &[String]) -> Result<AccessToken> {
        let key = cache_key(scopes);

        // use cached token if still valid
        {
            let cache = self.cache.lock().await;
            if let Some(token) = cache.get(&key).and_then(|cached| cached.at(Instant::now())) {
                return Ok(token);
            }
        }

        // if we drop through we need to fetch a new token
        let mut token_req = self.oauth.exchange_client_credentials();
        for scope in scopes {
            token_req = token_req.add_scope(Scope::new(scope.clone()));
        }

        let send = |request| send(self.http.clone(), request);
        let token_resp = token_req.request_async(&send).await.map_err(|err| match err {
            RequestTokenError::Request(err) => anyhow::Error::from(err),
            err => anyhow!("the token server refused the request: {err}"),
        })?;
        let access_token = AccessToken::from(token_resp);
        let now = Instant::now();

        // double-check locking as another task may have refreshed this entry
        let mut cache = self.cache.lock().await;
        if let Some(token) = cache.get(&key).and_then(|cached| cached.at(now)) {
            return Ok(token);
        }
        cache.insert(key, CachedToken::new(&access_token, now));
        drop(cache);

        Ok(access_token)
    }
}

// the HTTP client `oauth2` sends through, since `oauth2` drops the status a
// failure is told apart by; it owns its client so its future borrows nothing
async fn send(client: reqwest::Client, request: HttpRequest) -> Result<HttpResponse, Error> {
    let request =
        request.try_into().map_err(|err: reqwest::Error| Error::Other(err.to_string()))?;
    let response = client.execute(request).await.map_err(unavailable)?;

    let status = response.status();
    if status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        return Err(Error::Unavailable(format!("the token server answered {status}")));
    }

    let mut builder = http::Response::builder().status(status).version(response.version());
    for (name, value) in response.headers() {
        builder = builder.header(name, value);
    }
    let body = response.bytes().await.map_err(unavailable)?;
    builder.body(body.to_vec()).map_err(|err| Error::Other(err.to_string()))
}

fn unavailable(err: reqwest::Error) -> Error {
    Error::Unavailable(format!("requesting a token: {:#}", anyhow::Error::from(err)))
}

impl Identity for TokenManager {
    fn get_token(&self, scopes: Vec<String>) -> FutureResult<AccessToken> {
        tracing::debug!("getting token");
        let token_manager = self.clone();
        async move { token_manager.token(&scopes).await }.boxed()
    }
}

struct CachedToken {
    token: String,
    issued_at: Instant,
    lifetime: Duration,
}

impl CachedToken {
    fn new(access_token: &AccessToken, issued_at: Instant) -> Self {
        Self {
            token: access_token.token.clone(),
            issued_at,
            lifetime: Duration::from_secs(access_token.expires_in),
        }
    }

    // the token and the whole seconds it has left at `now`, or `None` once
    // less than a second is left, since the seam reports nothing finer
    fn at(&self, now: Instant) -> Option<AccessToken> {
        let left = self.lifetime.saturating_sub(now.saturating_duration_since(self.issued_at));
        (left.as_secs() > 0).then(|| AccessToken {
            token: self.token.clone(),
            expires_in: left.as_secs(),
        })
    }
}

// order- and duplicate-insensitive
fn cache_key(scopes: &[String]) -> Vec<String> {
    let mut key = scopes.to_vec();
    key.sort_unstable();
    key.dedup();
    key
}

type TokenResponse = StandardTokenResponse<EmptyExtraTokenFields, BasicTokenType>;

impl From<TokenResponse> for AccessToken {
    fn from(token_resp: TokenResponse) -> Self {
        let token = token_resp.access_token().secret().clone();
        let expires_in = token_resp.expires_in().unwrap_or(Duration::from_hours(1));

        Self {
            token,
            expires_in: expires_in.as_secs(),
        }
    }
}
