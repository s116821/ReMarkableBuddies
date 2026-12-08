//! Connected Google Desktop consent. The host carries a loopback result only.
use super::*;
use crate::storage::drive::{
    json_response, response_read_error, TransportFailure, DRIVE_API, TOKEN_URL,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

const CALLBACK_PATH: &str = "/oauth/callback";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const PENDING_LIFETIME_SECONDS: u64 = 600;
// Leave headroom for the existing wired command deadline and its verified readback.
const PROVIDER_WINDOW: Duration = Duration::from_secs(6);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum Request {
    BeginConsent {
        control_version: u32,
        expected_mode: ModeToken,
        operation: Uuid,
        redirect_port: u16,
    },
    FinishConsent {
        control_version: u32,
        operation: Uuid,
        state: String,
        code: String,
    },
    CancelConsent {
        control_version: u32,
        operation: Uuid,
    },
    CheckConnection {
        control_version: u32,
        expected_mode: Option<ModeToken>,
    },
}

impl Request {
    pub(super) fn identity(&self) -> (Option<&'static str>, Option<Uuid>) {
        match self {
            Self::BeginConsent { operation, .. } => (Some("begin-consent"), Some(*operation)),
            Self::FinishConsent { operation, .. } => (Some("finish-consent"), Some(*operation)),
            Self::CancelConsent { operation, .. } => (Some("cancel-consent"), Some(*operation)),
            Self::CheckConnection { .. } => (Some("check-connection"), None),
        }
    }

    pub(super) fn validate(&self) -> Checked<()> {
        let (version, fields_valid) = match self {
            Self::BeginConsent {
                control_version,
                expected_mode,
                redirect_port,
                ..
            } => (
                *control_version,
                expected_mode.valid() && *redirect_port >= 1024,
            ),
            Self::FinishConsent {
                control_version,
                state,
                code,
                ..
            } => (
                *control_version,
                state.len() == 64 && ascii_secret(code, 4096),
            ),
            Self::CancelConsent {
                control_version, ..
            } => (*control_version, true),
            Self::CheckConnection {
                control_version,
                expected_mode,
            } => (
                *control_version,
                expected_mode.as_ref().is_none_or(ModeToken::valid),
            ),
        };
        if version != 1 {
            return Err(Status::Unsupported);
        }
        if !fields_valid || self.identity().1.is_some_and(|value| value.is_nil()) {
            return Err(Status::InvalidInput);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Registration {
    schema: u32,
    #[serde(rename = "type")]
    kind: String,
    client_id: String,
    client_secret: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    operation: Uuid,
    original: Original,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reconnect: Option<reconnect::Reconnect>,
    registration_sha256: String,
    redirect_port: u16,
    state: String,
    // Clearing the verifier claims the callback before the first provider call.
    verifier: Option<String>,
    expires_at: u64,
}

fn sibling(current: &Observed, name: &str) -> PathBuf {
    current.target.with_file_name(name)
}

pub(crate) fn installed_drive_client_id() -> Option<&'static str> {
    option_env!("REMARKABLE_BUDDIES_GOOGLE_DESKTOP_CLIENT_ID").filter(|id| valid_client_id(id))
}

fn valid_client_id(client_id: &str) -> bool {
    client_id.len() <= 256
        && client_id
            .strip_suffix(".apps.googleusercontent.com")
            .is_some_and(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
}

fn registration(config: &Path, target: &Path) -> Checked<(Registration, String)> {
    let (registration, sha256) = if let Some(file) =
        read_control_leaf(config, &target.with_file_name("drive-client.json"))?
    {
        let value = strict_json(&file.bytes).map_err(|_| Status::Unsupported)?;
        let registration = serde_json::from_value(value).map_err(|_| Status::Unsupported)?;
        (registration, digest(&file.bytes))
    } else {
        // The release build may supply the existing public Desktop registration ID.
        // Protected local overrides also support a development registration with a secret.
        let client_id = installed_drive_client_id().ok_or(Status::Unsupported)?;
        let registration = Registration {
            schema: 1,
            kind: "google-desktop".into(),
            client_id: client_id.into(),
            client_secret: None,
        };
        (registration, digest(client_id.as_bytes()))
    };
    if registration.schema != 1
        || registration.kind != "google-desktop"
        || !valid_client_id(&registration.client_id)
        || registration
            .client_secret
            .as_ref()
            .is_some_and(|secret| !ascii_secret(secret, 1024))
    {
        return Err(Status::Unsupported);
    }
    Ok((registration, sha256))
}

/// Pins the same registration that tablet consent used. A local override may
/// supply that registration's secret, but cannot approve a different client.
pub(crate) struct InstalledDriveRegistration {
    config: PathBuf,
    target: PathBuf,
    revision: String,
}

impl InstalledDriveRegistration {
    pub(crate) fn pin(config: &Path, store: &Store, allowed_client_id: &str) -> Option<Self> {
        store.verify_drive_credential_root().ok()?;
        let target = store.paths.credentials.join("drive.json");
        let (registered, revision) = registration(config, &target).ok()?;
        (registered.client_id == allowed_client_id).then(|| Self {
            config: config.to_owned(),
            target,
            revision,
        })
    }

    pub(crate) fn matches(&self, grant: &Credentials) -> bool {
        registration(&self.config, &self.target).is_ok_and(|(registered, revision)| {
            revision == self.revision
                && registered.client_id == grant.client_id
                && registered.client_secret == grant.client_secret
        })
    }
}

fn pending(config: &Path, target: &Path) -> Checked<Option<(Pending, leaf::Leaf)>> {
    let Some(file) = read_control_leaf(config, target)? else {
        return Ok(None);
    };
    let value = strict_json(&file.bytes).map_err(|_| Status::Unavailable)?;
    let record = serde_json::from_value(value).map_err(|_| Status::Unavailable)?;
    Ok(Some((record, file)))
}

fn update_pending(
    config: &Path,
    current: &Observed,
    observe_current: &dyn Fn() -> Checked<Observed>,
    before: Option<&leaf::Leaf>,
    after: Option<&Pending>,
) -> Checked<()> {
    let target = sibling(current, "drive-consent.json");
    let bytes = after
        .map(serde_json::to_vec)
        .transpose()
        .map_err(|_| Status::Unavailable)?;
    write_control_leaf(config, &target, before, bytes.as_deref(), || {
        (observe_current()?.original == current.original)
            .then_some(())
            .ok_or(Status::Conflict)
    })
}

fn redirect(port: u16) -> String {
    format!("http://127.0.0.1:{port}{CALLBACK_PATH}")
}

fn nonce() -> String {
    Uuid::new_v4().simple().to_string()
}

fn authorization_url(client_id: &str, request: &Pending, verifier: &str) -> String {
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
    let redirect = redirect(request.redirect_port);
    let query = [
        ("client_id", client_id),
        ("redirect_uri", &redirect),
        ("response_type", "code"),
        ("scope", APP_SCOPE),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("state", &request.state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]
    .into_iter()
    .map(|(key, value)| format!("{key}={}", utf8_percent_encode(value, NON_ALPHANUMERIC)))
    .collect::<Vec<_>>()
    .join("&");
    format!("{AUTH_URL}?{query}")
}

fn installed(current: &Observed) -> Checked<Option<Credentials>> {
    let Slot::Present { sha256, .. } = &current.original.slot else {
        return Ok(None);
    };
    let bytes =
        crate::config::read_secret_file(&current.target).map_err(|_| Status::Unavailable)?;
    if digest(&bytes) != *sha256 {
        return Err(Status::Conflict);
    }
    let grant = decode(&bytes)?;
    if grant.scopes != [APP_SCOPE]
        || !ascii_secret(&grant.access_token, 16_384)
        || !ascii_secret(&grant.client_id, 256)
        || !ascii_secret(&grant.account_permission_id, 200)
        || (!grant.refresh_token.is_empty() && !ascii_secret(&grant.refresh_token, 16_384))
        || grant
            .client_secret
            .as_ref()
            .is_some_and(|secret| !ascii_secret(secret, 1024))
    {
        return Err(Status::Unsupported);
    }
    Ok(Some(grant))
}

fn publish_grant(
    config: &Path,
    identity: (Option<&'static str>, Option<Uuid>),
    original: Original,
    grant: &Credentials,
    current: &dyn Fn() -> Checked<Observed>,
    hook: impl FnMut(Phase) -> Checked<()>,
) -> Checked<Report> {
    let credential_b64 =
        STANDARD.encode(serde_json::to_vec(grant).map_err(|_| Status::InvalidInput)?);
    let binding_sha256 = grant.binding_digest();
    let collection = grant.collection;
    let change = if matches!(&original.slot, Slot::Absent {}) {
        Change::Create {
            collection,
            binding_sha256,
            credential_b64,
        }
    } else {
        Change::Replace {
            collection,
            binding_sha256,
            credential_b64,
        }
    };
    let mut report = handle(
        super::Request::Apply {
            control_version: 1,
            operation: identity.1.unwrap_or_else(Uuid::new_v4),
            original,
            change,
        },
        config,
        current,
        hook,
    );
    report.action = identity.0;
    report.operation = identity.1;
    Ok(report)
}

pub(super) struct TokenGrant {
    pub(super) access_token: String,
    pub(super) refresh_token: Option<String>,
    pub(super) expires_at: u64,
    pub(super) exact_scope_returned: bool,
}

pub(super) struct Account {
    pub(super) permission_id: String,
    pub(super) label: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum ProviderError {
    AuthorizationRequired,
    Temporary,
    Unavailable,
}

impl ProviderError {
    fn report(self, identity: (Option<&'static str>, Option<Uuid>)) -> Report {
        let outcome = match self {
            Self::AuthorizationRequired => "authorization-required",
            Self::Temporary | Self::Unavailable => "unavailable",
        };
        Report::new(identity.0, identity.1, outcome)
    }
}

pub(super) type ProviderResult<T> = Result<T, ProviderError>;

pub(super) trait Provider {
    fn exchange(
        &self,
        client: &Registration,
        redirect_uri: &str,
        verifier: &str,
        code: &str,
        deadline: Instant,
    ) -> ProviderResult<TokenGrant>;
    fn refresh(&self, grant: &Credentials, deadline: Instant) -> ProviderResult<TokenGrant>;
    fn account(&self, token: &str, deadline: Instant) -> ProviderResult<Account>;
}

pub(super) struct Google;

fn agent(deadline: Instant) -> ProviderResult<ureq::Agent> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(ProviderError::Unavailable);
    }
    Ok(ureq::Agent::config_builder()
        .timeout_global(Some(remaining))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .new_agent())
}

fn provider_response(response: ureq::http::Response<ureq::Body>) -> ProviderResult<Value> {
    let asks_to_wait = response.headers().contains_key("retry-after");
    json_response(response).map_err(|error| match error.downcast_ref::<TransportFailure>() {
        Some(failure) if failure.authorization_required => ProviderError::AuthorizationRequired,
        Some(failure) if failure.retryable && !asks_to_wait => ProviderError::Temporary,
        None if error.is::<std::io::Error>() && !asks_to_wait => ProviderError::Temporary,
        _ => ProviderError::Unavailable,
    })
}

fn token_request<'a>(
    mut fields: Vec<(&str, &'a str)>,
    secret: Option<&'a str>,
    deadline: Instant,
) -> ProviderResult<TokenGrant> {
    if let Some(secret) = secret {
        fields.push(("client_secret", secret));
    }
    let response = agent(deadline)?
        .post(TOKEN_URL)
        .send_form(fields)
        .map_err(|_| ProviderError::Unavailable)?;
    let value = provider_response(response)?;
    let token_type = value["token_type"].as_str().unwrap_or_default();
    let access_token = value["access_token"]
        .as_str()
        .filter(|token| ascii_secret(token, 16_384))
        .ok_or(ProviderError::Unavailable)?;
    let refresh_token = match value.get("refresh_token") {
        Some(field) => Some(
            field
                .as_str()
                .filter(|token| ascii_secret(token, 16_384))
                .ok_or(ProviderError::Unavailable)?
                .to_owned(),
        ),
        None => None,
    };
    let lifetime = value["expires_in"]
        .as_u64()
        .filter(|lifetime| (1..=86_400).contains(lifetime))
        .ok_or(ProviderError::Unavailable)?;
    let exact_scope_returned = if let Some(scope) = value.get("scope") {
        if !scope
            .as_str()
            .is_some_and(|scope| scope.split_whitespace().eq([APP_SCOPE]))
        {
            return Err(ProviderError::AuthorizationRequired);
        }
        true
    } else {
        false
    };
    if !token_type.eq_ignore_ascii_case("bearer") {
        return Err(ProviderError::Unavailable);
    }
    Ok(TokenGrant {
        access_token: access_token.into(),
        refresh_token,
        expires_at: unix_seconds()
            .map_err(|_| ProviderError::Unavailable)?
            .saturating_add(lifetime),
        exact_scope_returned,
    })
}

impl Provider for Google {
    fn exchange(
        &self,
        client: &Registration,
        redirect_uri: &str,
        verifier: &str,
        code: &str,
        deadline: Instant,
    ) -> ProviderResult<TokenGrant> {
        token_request(
            vec![
                ("client_id", &client.client_id),
                ("redirect_uri", redirect_uri),
                ("code_verifier", verifier),
                ("code", code),
                ("grant_type", "authorization_code"),
            ],
            client.client_secret.as_deref(),
            deadline,
        )
    }

    fn refresh(&self, grant: &Credentials, deadline: Instant) -> ProviderResult<TokenGrant> {
        token_request(
            vec![
                ("client_id", &grant.client_id),
                ("refresh_token", &grant.refresh_token),
                ("grant_type", "refresh_token"),
            ],
            grant.client_secret.as_deref(),
            deadline,
        )
    }

    fn account(&self, token: &str, deadline: Instant) -> ProviderResult<Account> {
        let response = agent(deadline)?
            .get(format!("{DRIVE_API}/about"))
            .query("fields", "user(permissionId,emailAddress,displayName)")
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .map_err(|error| {
                if response_read_error(error).is::<std::io::Error>() {
                    ProviderError::Temporary
                } else {
                    ProviderError::Unavailable
                }
            })?;
        let value = provider_response(response)?;
        let user = &value["user"];
        let permission_id = user["permissionId"]
            .as_str()
            .filter(|id| ascii_secret(id, 200))
            .ok_or(ProviderError::Unavailable)?
            .to_owned();
        let label = [&user["emailAddress"], &user["displayName"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|text| {
                !text.trim().is_empty() && text.len() <= 320 && !text.chars().any(char::is_control)
            })
            .map(str::to_owned);
        Ok(Account {
            permission_id,
            label,
        })
    }
}

type Identity = (Option<&'static str>, Option<Uuid>);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LiveDriveRequest {
    expected_mode: Option<ModeToken>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LiveDriveObservation {
    original: Original,
    health: Option<HealthSample>,
}

impl LiveDriveObservation {
    fn new(store: &Store, original: Original) -> Self {
        let health = backup_health(store, &original);
        Self { original, health }
    }

    fn report(self, identity: Identity) -> Checked<Report> {
        if matches!(self.original.slot, Slot::Absent {}) {
            return evidence(identity, "not-connected", &self.original);
        }
        let mut report = evidence(identity, "observed", &self.original)?;
        report.connection = Some(connection(&self.original, self.health, false, None));
        Ok(report)
    }
}

pub(crate) fn observe_live_drive(
    config: &Path,
    store: &Store,
    request: LiveDriveRequest,
) -> Checked<LiveDriveObservation> {
    if request
        .expected_mode
        .as_ref()
        .is_some_and(|token| !token.valid())
    {
        return Err(Status::InvalidInput);
    }
    if !store
        .ordinary_isolated_family()
        .map_err(|_| Status::Unavailable)?
    {
        return Err(Status::Unsupported);
    }
    store
        .with_credential_mode(|read_mode| {
            let current = observe(config, store, read_mode().map_err(|_| Status::Unavailable)?)?;
            if request
                .expected_mode
                .as_ref()
                .is_some_and(|token| *token != current.original.mode_token)
            {
                return Err(Status::Conflict);
            }
            Ok(LiveDriveObservation::new(store, current.original))
        })
        .map_err(|_| Status::Unavailable)?
}

fn check_running(
    config: &Path,
    expected_mode: Option<ModeToken>,
    identity: Identity,
) -> Checked<Report> {
    let request = LiveDriveRequest { expected_mode };
    let live = crate::config::personalization::forward_drive_status(config, &request)
        .map_err(|_| Status::Busy)??;
    if !live.original.valid()
        || request
            .expected_mode
            .as_ref()
            .is_some_and(|token| *token != live.original.mode_token)
    {
        return Err(Status::Conflict);
    }
    live.report(identity)
}

pub(super) fn run(
    request: Request,
    config: &Path,
    provider: &impl Provider,
    output: &mut ModeReport,
    hook: impl FnMut(Phase) -> Checked<()>,
) -> Checked<Report> {
    let identity = request.identity();
    let custody = match Custody::open(config) {
        Ok(custody) => custody,
        Err(Status::Busy) => {
            if let Request::CheckConnection { expected_mode, .. } = request {
                return check_running(config, expected_mode, identity);
            }
            return Err(Status::Busy);
        }
        Err(status) => return Err(status),
    };
    let report = match request {
        Request::BeginConsent {
            expected_mode,
            operation,
            redirect_port,
            ..
        } => custody.with_observation(config, |observe_current| {
            let current = observe_current()?;
            if current.original.mode_token != expected_mode {
                return Err(Status::Conflict);
            }
            let reconnect = if reconnect::needs_retained_binding(&current.original) {
                let Some(retained) = reconnect::load(config, &current)? else {
                    return Ok(Report::new(identity.0, identity.1, "recovery-required"));
                };
                Some(retained)
            } else {
                None
            };
            let (client, registration_sha256) = registration(config, &current.target)?;
            if installed(&current)?.is_some_and(|existing| existing.client_id != client.client_id)
                || reconnect
                    .as_ref()
                    .is_some_and(|saved| !saved.matches_client(&client.client_id))
            {
                return Err(Status::Conflict);
            }
            let target = sibling(&current, "drive-consent.json");
            let existing = pending(config, &target)?;
            let now = unix_seconds()?;
            if existing
                .as_ref()
                .is_some_and(|(old, _)| old.expires_at > now)
            {
                return Err(Status::Busy);
            }
            let verifier = format!("{}{}", nonce(), nonce());
            let record = Pending {
                operation,
                original: current.original.clone(),
                reconnect,
                registration_sha256,
                redirect_port,
                state: format!("{}{}", nonce(), nonce()),
                verifier: Some(verifier.clone()),
                expires_at: now.saturating_add(PENDING_LIFETIME_SECONDS),
            };
            update_pending(
                config,
                &current,
                observe_current,
                existing.as_ref().map(|(_, file)| file),
                Some(&record),
            )?;
            let mut report = evidence(identity, "consent-required", &current.original)?;
            report.consent = Some(json!({
                "authorization_url": authorization_url(&client.client_id, &record, &verifier),
                "expires_at_unix_seconds": record.expires_at,
            }));
            Ok(report)
        })??,
        Request::CancelConsent { operation, .. } => {
            custody.with_observation(config, |observe_current| {
                let current = observe_current()?;
                let target = sibling(&current, "drive-consent.json");
                let Some((record, file)) = pending(config, &target)? else {
                    return Ok(Report::new(identity.0, identity.1, "no-pending-consent"));
                };
                if record.operation != operation {
                    return Err(Status::Conflict);
                }
                update_pending(config, &current, observe_current, Some(&file), None)?;
                evidence(identity, "cancelled", &current.original)
            })??
        }
        Request::FinishConsent {
            operation,
            state,
            code,
            ..
        } => {
            return finish(
                config,
                custody,
                provider,
                output,
                (operation, &state, &code),
                hook,
            );
        }
        Request::CheckConnection {
            expected_mode: Some(expected_mode),
            ..
        } => {
            return check(
                config,
                custody,
                provider,
                output,
                identity,
                expected_mode,
                hook,
            );
        }
        Request::CheckConnection {
            expected_mode: None,
            ..
        } => custody.with_observation(config, |observe_current| {
            LiveDriveObservation::new(&custody.store, observe_current()?.original).report(identity)
        })??,
    };
    custody.retain(output);
    Ok(report)
}

fn finish(
    config: &Path,
    custody: Custody,
    provider: &impl Provider,
    output: &mut ModeReport,
    callback: (Uuid, &str, &str),
    hook: impl FnMut(Phase) -> Checked<()>,
) -> Checked<Report> {
    let (operation, state, code) = callback;
    let identity = (Some("finish-consent"), Some(operation));
    let (record, claimed, client, verifier) =
        custody.with_observation(config, |observe_current| {
            let current = observe_current()?;
            let target = sibling(&current, "drive-consent.json");
            let (mut record, file) = pending(config, &target)?.ok_or(Status::Conflict)?;
            let (client, revision) = registration(config, &current.target)?;
            if record.operation != operation
                || record.state != state
                || record.original != current.original
                || record.registration_sha256 != revision
                || record.expires_at <= unix_seconds()?
                || record.reconnect.is_some()
                    != reconnect::needs_retained_binding(&current.original)
            {
                return Err(Status::Conflict);
            }
            if let Some(reconnect) = &record.reconnect {
                reconnect.verify_current(config, &current)?;
                if !reconnect.matches_client(&client.client_id) {
                    return Err(Status::Conflict);
                }
            }
            let verifier = record.verifier.take().ok_or(Status::Conflict)?;
            update_pending(
                config,
                &current,
                observe_current,
                Some(&file),
                Some(&record),
            )?;
            let claimed = read_control_leaf(config, &target)?.ok_or(Status::Unavailable)?;
            if claimed.bytes != serde_json::to_vec(&record).map_err(|_| Status::Unavailable)? {
                return Err(Status::Conflict);
            }
            Ok((record, claimed, client, verifier))
        })??;
    drop(custody);

    let deadline = Instant::now() + PROVIDER_WINDOW;
    let exchange = (|| {
        let token = provider.exchange(
            &client,
            &redirect(record.redirect_port),
            &verifier,
            code,
            deadline,
        )?;
        let refresh_token = token
            .refresh_token
            .ok_or(ProviderError::AuthorizationRequired)?;
        if !token.exact_scope_returned {
            return Err(ProviderError::AuthorizationRequired);
        }
        let account = provider.account(&token.access_token, deadline)?;
        let collection = match &record.original.slot {
            Slot::Present { collection, .. } => *collection,
            Slot::Absent {} => record
                .reconnect
                .as_ref()
                .map_or_else(Uuid::new_v4, |saved| saved.collection),
        };
        Ok((
            Credentials {
                credential_version: 1,
                client_id: client.client_id,
                client_secret: client.client_secret,
                access_token: token.access_token,
                refresh_token,
                expires_at: token.expires_at,
                scopes: vec![APP_SCOPE.into()],
                account_permission_id: account.permission_id,
                collection,
            },
            account.label,
        ))
    })();

    let custody = Custody::open(config)?;
    let report = custody.with_observation(config, |observe_current| {
        let current = observe_current()?;
        let (_, new_registration) = registration(config, &current.target)?;
        if record.original != current.original
            || record.expires_at <= unix_seconds()?
            || record.registration_sha256 != new_registration
        {
            return Err(Status::Conflict);
        }
        // Cancel or replacement while the exchange was out of the Store invalidates this claim.
        update_pending(config, &current, observe_current, Some(&claimed), None)?;
        let (grant, account_label) = match exchange {
            Ok(receipt) => receipt,
            Err(error) => return Ok(error.report(identity)),
        };
        let pinned = || {
            let observed = observe_current()?;
            if let Some(reconnect) = &record.reconnect {
                reconnect.verify_current(config, &observed)?;
            }
            Ok(observed)
        };
        let mut report = publish_grant(config, identity, record.original, &grant, &pinned, hook)?;
        if report.outcome == "verified" {
            report.connection = Some(verified_connection(
                &custody.store,
                &current.original,
                account_label,
            ));
        }
        Ok(report)
    })??;
    custody.retain(output);
    Ok(report)
}

fn verify_connection(
    provider: &impl Provider,
    grant: &mut Credentials,
) -> ProviderResult<(Option<String>, bool)> {
    let deadline = Instant::now() + PROVIDER_WINDOW;
    let now = unix_seconds().map_err(|_| ProviderError::Unavailable)?;
    if grant.expires_at > now.saturating_add(60) {
        match provider.account(&grant.access_token, deadline) {
            Ok(account) if account.permission_id == grant.account_permission_id => {
                return Ok((account.label, false));
            }
            Ok(_) => return Err(ProviderError::AuthorizationRequired),
            Err(ProviderError::AuthorizationRequired) => {}
            Err(error) => return Err(error),
        }
    }
    if grant.refresh_token.is_empty() {
        return Err(ProviderError::AuthorizationRequired);
    }
    let token = provider.refresh(grant, deadline)?;
    let rotated = token
        .refresh_token
        .as_deref()
        .is_some_and(|replacement| replacement != grant.refresh_token);
    if rotated && !token.exact_scope_returned {
        return Err(ProviderError::AuthorizationRequired);
    }
    // Google may already have retired the old refresh token. Repeat only the
    // read of the account with the bearer we just received, on the same deadline.
    let account = match provider.account(&token.access_token, deadline) {
        Err(ProviderError::Temporary) if rotated && Instant::now() < deadline => {
            provider.account(&token.access_token, deadline)?
        }
        result => result?,
    };
    if account.permission_id != grant.account_permission_id {
        return Err(ProviderError::AuthorizationRequired);
    }
    let renewed =
        rotated || grant.access_token != token.access_token || grant.expires_at != token.expires_at;
    if let Some(refresh) = token.refresh_token {
        grant.refresh_token = refresh;
    }
    grant.access_token = token.access_token;
    grant.expires_at = token.expires_at;
    Ok((account.label, renewed))
}

fn check(
    config: &Path,
    custody: Custody,
    provider: &impl Provider,
    output: &mut ModeReport,
    identity: Identity,
    expected_mode: ModeToken,
    hook: impl FnMut(Phase) -> Checked<()>,
) -> Checked<Report> {
    let (original, grant) = custody.with_observation(config, |observe_current| {
        let current = observe_current()?;
        if current.original.mode_token != expected_mode {
            return Err(Status::Conflict);
        }
        let grant = installed(&current)?;
        Ok((current.original, grant))
    })??;
    let Some(mut grant) = grant else {
        let report = custody.with_observation(config, |observe_current| {
            let current = observe_current()?;
            if current.original != original {
                return Err(Status::Conflict);
            }
            evidence(identity, "not-connected", &current.original)
        })??;
        custody.retain(output);
        return Ok(report);
    };
    // Retain the Store and mode owner across refresh so no other process can rotate
    // the same installed grant while the network request is in progress.
    let verified = verify_connection(provider, &mut grant);
    let report = custody.with_observation(config, |observe_current| {
        let current = observe_current()?;
        if current.original != original {
            return Err(Status::Conflict);
        }
        let (account_label, renewed) = match verified {
            Ok(result) => result,
            Err(error) => return Ok(error.report(identity)),
        };
        let mut report = if renewed {
            publish_grant(config, identity, original, &grant, observe_current, hook)?
        } else {
            evidence(identity, "verified", &current.original)?
        };
        if report.outcome == "verified" {
            report.connection = Some(verified_connection(
                &custody.store,
                &current.original,
                account_label,
            ));
        }
        Ok(report)
    })??;
    custody.retain(output);
    Ok(report)
}

#[derive(Serialize, Deserialize)]
struct Health {
    version: u32,
    mode: String,
    status: crate::storage::sync::Status,
    device: Uuid,
    backup: Uuid,
    latest_verified: Option<VerifiedBackup>,
}

#[derive(Serialize, Deserialize)]
struct HealthSample {
    health: Health,
    reported_at_unix_seconds: u64,
}

#[derive(Serialize, Deserialize)]
struct VerifiedBackup {
    marker_sha256: String,
    complete_media: bool,
    verified_at_unix_seconds: u64,
}

fn latest_health(store: &Store, original: &Original, backup: Uuid) -> Option<HealthSample> {
    let path = store.paths.data.join("sync/health.json");
    files::safe_path(&path).ok()?;
    // The publisher replaces the health file atomically. Read the status and
    // its timestamp from the same open file even if a new report arrives.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > MAX_CONTROL_FILE as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_CONTROL_FILE as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let after = file.metadata().ok()?;
    let modified = before.modified().ok()?;
    if bytes.len() as u64 != before.len()
        || after.len() != before.len()
        || after.modified().ok()? != modified
    {
        return None;
    }
    let report: Health = serde_json::from_value(strict_json(&bytes).ok()?).ok()?;
    (report.version == 1
        && report.mode == "isolated-backup"
        && report.device == original.device
        && report.backup == backup
        && report.latest_verified.as_ref().is_none_or(|last| {
            valid_digest(&last.marker_sha256) && last.verified_at_unix_seconds != 0
        }))
    .then_some(HealthSample {
        health: report,
        reported_at_unix_seconds: modified.duration_since(UNIX_EPOCH).ok()?.as_secs(),
    })
}

fn backup_health(store: &Store, original: &Original) -> Option<HealthSample> {
    match original.mode {
        SyncMode::IsolatedBackup { backup, .. } => latest_health(store, original, backup),
        _ => None,
    }
}

fn verified_connection(store: &Store, original: &Original, account_label: Option<String>) -> Value {
    connection(
        original,
        backup_health(store, original),
        true,
        account_label,
    )
}

fn connection(
    original: &Original,
    health: Option<HealthSample>,
    account_verified: bool,
    account_label: Option<String>,
) -> Value {
    let mode = match original.mode {
        SyncMode::IsolatedBackup { .. } => "isolated-backup",
        _ => "local-only",
    };
    let reported_at = health
        .as_ref()
        .map(|sample| sample.reported_at_unix_seconds);
    let age = unix_seconds()
        .ok()
        .zip(reported_at)
        .and_then(|(now, last)| now.checked_sub(last));
    json!({
        "account_verified": account_verified,
        "account_label": account_label,
        "backup": {
            "mode": mode,
            "last_reported_status": health.as_ref().map(|sample| sample.health.status),
            "last_reported_at_unix_seconds": reported_at,
            "last_reported_age_seconds": age,
            "latest_verified": health.and_then(|sample| sample.health.latest_verified),
        },
    })
}
