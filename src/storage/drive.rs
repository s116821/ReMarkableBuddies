//! Drive v3 wire adapter. No authorization UI, account discovery plugin or service API.
use super::{files, types::*};
use crate::config::read_secret_file;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(feature = "drive-slot-qualification")]
pub mod qualification;
#[cfg(test)]
pub(crate) mod shared_fixture;
/// Experimental REM-52 pointer transport; not connected to the sync worker.
pub mod slot;

pub const APP_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
pub(crate) const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub(crate) const DRIVE_API: &str = "https://www.googleapis.com/drive/v3";
const CHUNK: usize = 256 * 1024;
pub(super) const RESUMABLE_THRESHOLD: u64 = CHUNK as u64;
type VerifyCreate<'a> = dyn Fn(&mut GoogleDrive, &str, &ObjectRef) -> Result<()> + 'a;
type UploadChecks<'a> = (&'a dyn Fn(&GoogleDrive) -> Result<()>, &'a VerifyCreate<'a>);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub credential_version: u32,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: u64,
    pub scopes: Vec<String>,
    pub account_permission_id: String,
    pub collection: Uuid,
}
impl Credentials {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.credential_version == 1
                && !self.access_token.trim().is_empty()
                && !self.client_id.trim().is_empty(),
            "invalid Drive credentials"
        );
        ensure!(
            self.scopes.iter().any(|s| s == APP_SCOPE)
                && !self.account_permission_id.is_empty()
                && !self.collection.is_nil(),
            "Drive grant binding missing"
        );
        Ok(())
    }
    pub(crate) fn binding_digest(&self) -> String {
        digest(
            &serde_json::to_vec(&(
                &self.client_id,
                &self.account_permission_id,
                self.collection,
            ))
            .expect("string tuple serialization"),
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Tag {
    pub collection: Uuid,
    pub kind: String,
    pub sha256: String,
}
impl Tag {
    fn properties(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("buddy_protocol".into(), "1".into()),
            ("collection".into(), self.collection.to_string()),
            ("kind".into(), self.kind.clone()),
            ("sha256".into(), self.sha256.clone()),
        ])
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.collection.is_nil()
                && ["object", "manifest"].contains(&self.kind.as_str())
                && valid_digest(&self.sha256),
            "invalid remote identity"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFile {
    pub id: String,
    #[serde(default)]
    pub app_properties: BTreeMap<String, String>,
    #[serde(default)]
    pub trashed: bool,
}
impl RemoteFile {
    pub fn tag(&self) -> Result<Tag> {
        ensure!(
            self.app_properties
                .get("buddy_protocol")
                .map(String::as_str)
                == Some("1"),
            "unsupported remote protocol"
        );
        let get = |key: &str| {
            self.app_properties
                .get(key)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing remote identity"))
        };
        let tag = Tag {
            collection: get("collection")?
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid remote collection"))?,
            kind: get("kind")?,
            sha256: get("sha256")?,
        };
        tag.validate()?;
        Ok(tag)
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub file_id: String,
    #[serde(default)]
    pub removed: bool,
    pub file: Option<RemoteFile>,
}
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
    pub checkpoint: Option<String>,
}

// Deliberately no Debug: an upload location is a bearer-like private URL.
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UploadSession {
    pub uri: Option<String>,
    pub offset: u64,
}
pub enum UploadProgress {
    Complete,
    Pending,
    Expired,
}

#[derive(Debug)]
pub struct TransportFailure {
    pub status: u16,
    pub retry_after_seconds: Option<u64>,
    pub retryable: bool,
    pub authorization_required: bool,
}
impl std::fmt::Display for TransportFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Drive transport status {}", self.status)
    }
}
impl std::error::Error for TransportFailure {}

pub(super) fn isolated_authorization_required() -> anyhow::Error {
    TransportFailure {
        status: 403,
        retry_after_seconds: None,
        retryable: false,
        authorization_required: true,
    }
    .into()
}

pub trait DriveTransport: Send {
    fn authorize(&mut self, collection: Uuid) -> Result<()>;
    fn start_token(&mut self) -> Result<String>;
    fn list(&mut self, page: Option<&str>) -> Result<Page<RemoteFile>>;
    fn changes(&mut self, page: &str) -> Result<Page<Change>>;
    fn download(&mut self, id: &str, limit: u64) -> Result<Vec<u8>>;
    fn download_to(
        &mut self,
        id: &str,
        reference: &ObjectRef,
        path: &std::path::Path,
    ) -> Result<()> {
        let bytes = self.download(id, reference.bytes)?;
        files::copy_verified(path, bytes.as_slice(), reference)
    }
    fn verify(&mut self, id: &str, reference: &ObjectRef) -> Result<()> {
        let bytes = self.download(id, reference.bytes)?;
        files::verify_reader(bytes.as_slice(), reference)
    }
    fn allocate(&mut self) -> Result<String>;
    fn upload(
        &mut self,
        id: &str,
        tag: &Tag,
        bytes: &mut files::Source,
        session: &mut UploadSession,
    ) -> Result<UploadProgress>;
}

struct IsolatedGrant {
    revision: String,
    read_only: bool,
    pending: Option<PendingRefresh>,
    #[cfg(target_os = "linux")]
    writer: Option<Box<crate::mode_maintenance::RefreshWriter>>,
}

struct PendingRefresh {
    bearer: String,
    refresh: String,
    expires_at: u64,
}

impl IsolatedGrant {
    fn install_pending(&mut self) -> Result<()> {
        let pending = self
            .pending
            .as_ref()
            .ok_or_else(isolated_authorization_required)?;
        #[cfg(target_os = "linux")]
        {
            self.revision = self
                .writer
                .as_mut()
                .ok_or_else(isolated_authorization_required)?
                .rotate(&pending.refresh)
                .map_err(|_| isolated_authorization_required())?;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &pending.refresh;
            Err(isolated_authorization_required())
        }
    }
}

pub struct GoogleDrive {
    agent: ureq::Agent,
    credential_path: PathBuf,
    credentials: Credentials,
    api: String,
    upload_api: String,
    token_url: String,
    token_info_url: String,
    request_deadline: Option<std::time::Instant>,
    request_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    isolated_grant: Option<IsolatedGrant>,
    #[cfg(target_os = "linux")]
    installed_registration: Option<crate::mode_maintenance::InstalledDriveRegistration>,
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
#[derive(Debug)]
pub(super) struct InvalidRemoteData;
impl std::fmt::Display for InvalidRemoteData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid Drive response")
    }
}
impl std::error::Error for InvalidRemoteData {}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| InvalidRemoteData.into())
}
pub(crate) fn id(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 256
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
        "invalid Drive file ID"
    );
    Ok(())
}
pub(super) fn validate_properties(properties: &BTreeMap<String, String>) -> Result<()> {
    ensure!(
        !properties.is_empty() && properties.len() <= 30,
        "invalid private Drive properties"
    );
    for (key, value) in properties {
        ensure!(
            key.len() + value.len() <= 124,
            "private Drive property too large"
        );
        id(key)?;
        id(value)?;
    }
    Ok(())
}
pub(crate) fn response_read_error(error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::ConnectionFailed
        | ureq::Error::HostNotFound => {
            std::io::Error::other("Drive connection or response interrupted").into()
        }
        _ => anyhow::anyhow!("Drive response read failed"),
    }
}
pub(crate) fn json_response(mut response: ureq::http::Response<ureq::Body>) -> Result<Value> {
    check(&mut response)?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_METADATA as u64)
        .read_to_vec()
        .map_err(response_read_error)?;
    parse(&bytes)
}
fn check(response: &mut ureq::http::Response<ureq::Body>) -> Result<()> {
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let mut retryable = status == 429 || (500..600).contains(&status);
        let mut authorization_required = status == 401;
        if status == 403 || status == 400 {
            let body = response
                .body_mut()
                .with_config()
                .limit(64 * 1024)
                .read_to_vec()
                .unwrap_or_default();
            if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                let reason = value
                    .pointer("/error/errors/0/reason")
                    .and_then(Value::as_str);
                retryable = matches!(reason, Some("rateLimitExceeded" | "userRateLimitExceeded"));
                authorization_required = matches!(
                    reason,
                    Some("authError" | "appNotAuthorizedToFile" | "insufficientFilePermissions")
                ) || value.get("error").and_then(Value::as_str)
                    == Some("invalid_grant");
            }
        }
        return Err(TransportFailure {
            status,
            retryable,
            authorization_required,
            retry_after_seconds: response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse().ok())
                .map(|s: u64| s.min(3600)),
        }
        .into());
    }
    Ok(())
}
impl GoogleDrive {
    fn small_upload_request(metadata: &Value, bytes: &[u8]) -> (String, Vec<u8>) {
        let boundary = format!("buddy-{}", Uuid::new_v4());
        let mut body = format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        (format!("multipart/related; boundary={boundary}"), body)
    }

    fn send_small_upload(
        &self,
        token: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        self.bounded(self.agent.post(format!("{}/files", self.upload_api)))?
            .query("uploadType", "multipart")
            .header("Authorization", token)
            .header("Content-Type", content_type)
            .send(body)
            .map_err(|_| anyhow::anyhow!("Drive upload outcome unknown"))
    }

    pub(in crate::storage) fn binding_digest(&self) -> String {
        self.credentials.binding_digest()
    }
    pub fn open(credential_path: PathBuf) -> Result<Self> {
        let credentials: Credentials = parse(&read_secret_file(&credential_path)?)?;
        credentials.validate()?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();
        Ok(Self {
            agent,
            credential_path,
            credentials,
            api: DRIVE_API.into(),
            upload_api: "https://www.googleapis.com/upload/drive/v3".into(),
            token_url: TOKEN_URL.into(),
            token_info_url: "https://oauth2.googleapis.com/tokeninfo".into(),
            request_deadline: None,
            request_cancel: None,
            isolated_grant: None,
            #[cfg(target_os = "linux")]
            installed_registration: None,
        })
    }

    pub(crate) fn open_installed_isolated(
        store: &super::Store,
        config: &std::path::Path,
    ) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            let allowed = crate::mode_maintenance::installed_drive_client_id()
                .ok_or_else(isolated_authorization_required)?;
            Self::open_registered_isolated(store, config, allowed)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (store, config);
            Err(isolated_authorization_required())
        }
    }

    #[cfg(target_os = "linux")]
    fn open_registered_isolated(
        store: &super::Store,
        config: &std::path::Path,
        allowed_client_id: &str,
    ) -> Result<Self> {
        store.verify_drive_credential_root()?;
        let registration = crate::mode_maintenance::InstalledDriveRegistration::pin(
            config,
            store,
            allowed_client_id,
        )
        .ok_or_else(isolated_authorization_required)?;
        let path = store.paths.credentials.join("drive.json");
        let mut drive = Self::open(path.clone()).or_else(|error| {
            if !error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(error);
            }
            // Distinguish an empty credential slot from a vanished or unsafe
            // parent, or a file that changed during the protected read.
            store.verify_drive_credential_root()?;
            crate::config::model_credential::linux::parent(&store.paths.credentials)
                .map_err(|_| anyhow::anyhow!("protected credential directory unavailable"))?;
            match std::fs::symlink_metadata(&path) {
                Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {
                    Err(isolated_authorization_required())
                }
                _ => Err(error),
            }
        })?;
        drive.installed_registration = Some(registration);
        drive.check_registration(&drive.credentials)?;
        Ok(drive)
    }

    fn check_registration(&self, _credentials: &Credentials) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self
            .installed_registration
            .as_ref()
            .is_some_and(|registration| !registration.matches(_credentials))
        {
            return Err(isolated_authorization_required());
        }
        Ok(())
    }
    pub(in crate::storage) fn set_request_window(
        &mut self,
        deadline: Option<std::time::Instant>,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) {
        self.request_deadline = deadline;
        self.request_cancel = cancel;
    }
    fn bounded<B>(&self, request: ureq::RequestBuilder<B>) -> Result<ureq::RequestBuilder<B>> {
        self.check_registration(&self.credentials)?;
        ensure!(
            !self
                .request_cancel
                .as_ref()
                .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)),
            "Drive step canceled"
        );
        let Some(deadline) = self.request_deadline else {
            return Ok(request);
        };
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        ensure!(!remaining.is_zero(), "Drive step deadline");
        let ordinary = self
            .agent
            .config()
            .timeouts()
            .global
            .unwrap_or(Duration::from_secs(10));
        Ok(request
            .config()
            .timeout_global(Some(remaining.min(ordinary)))
            .build())
    }
    fn token(&mut self) -> Result<String> {
        if let Some(grant) = &self.isolated_grant {
            if !read_secret_file(&self.credential_path)
                .is_ok_and(|raw| digest(&raw) == grant.revision)
            {
                return Err(isolated_authorization_required());
            }
            if grant.pending.is_some() {
                return self.finish_pending_rotation();
            }
        }
        if self.credentials.expires_at <= now() + 60 {
            self.check_refresh_owner()?;
            ensure!(
                !self.credentials.refresh_token.is_empty(),
                "Drive authorization refresh required"
            );
            let mut fields = vec![
                ("client_id", self.credentials.client_id.as_str()),
                ("refresh_token", self.credentials.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ];
            if let Some(secret) = &self.credentials.client_secret {
                fields.push(("client_secret", secret));
            }
            let response = self
                .bounded(self.agent.post(&self.token_url))?
                .send_form(fields)
                .map_err(|_| anyhow::anyhow!("Drive token transport failed"))?;
            let value = json_response(response)?;
            self.check_registration(&self.credentials)?;
            if let Some(grant) = &self.isolated_grant {
                if !read_secret_file(&self.credential_path)
                    .is_ok_and(|raw| digest(&raw) == grant.revision)
                {
                    return Err(isolated_authorization_required());
                }
            }
            let token = value
                .get("access_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("Drive token response missing credential"))?;
            if let Some(scope) = value.get("scope") {
                if self.isolated_grant.is_some() {
                    if !scope
                        .as_str()
                        .is_some_and(|scopes| scopes.split_whitespace().eq([APP_SCOPE]))
                    {
                        return Err(isolated_authorization_required());
                    }
                } else if scope
                    .as_str()
                    .is_some_and(|scopes| !scopes.split_whitespace().any(|s| s == APP_SCOPE))
                {
                    anyhow::bail!("Drive grant lacks required scope");
                }
            }
            let expires_at = now()
                + value
                    .get("expires_in")
                    .and_then(Value::as_u64)
                    .filter(|v| *v <= 86400)
                    .ok_or_else(|| anyhow::anyhow!("invalid Drive token expiry"))?;
            if let Some(refresh) = value.get("refresh_token") {
                if self.isolated_grant.is_some() {
                    let refresh = refresh
                        .as_str()
                        .ok_or_else(isolated_authorization_required)?;
                    if refresh != self.credentials.refresh_token {
                        let grant = self
                            .isolated_grant
                            .as_mut()
                            .ok_or_else(isolated_authorization_required)?;
                        grant.pending = Some(PendingRefresh {
                            bearer: token.to_owned(),
                            refresh: refresh.to_owned(),
                            expires_at,
                        });
                        return self.finish_pending_rotation();
                    }
                } else if let Some(refresh) = refresh.as_str() {
                    self.credentials.refresh_token = refresh.into();
                }
            }
            self.credentials.access_token = token.into();
            self.credentials.expires_at = expires_at;
            if self.isolated_grant.is_none() {
                files::atomic_json(&self.credential_path, &self.credentials)?;
            }
        }
        Ok(format!("Bearer {}", self.credentials.access_token))
    }

    fn check_refresh_owner(&self) -> Result<()> {
        self.check_registration(&self.credentials)?;
        let Some(grant) = &self.isolated_grant else {
            return Ok(());
        };
        if grant.read_only {
            return Err(isolated_authorization_required());
        }
        #[cfg(target_os = "linux")]
        if !grant
            .writer
            .as_ref()
            .is_some_and(|writer| writer.is_current())
        {
            return Err(isolated_authorization_required());
        }
        #[cfg(not(target_os = "linux"))]
        if !(cfg!(test) && self.token_url.starts_with("http://127.0.0.1:")) {
            return Err(isolated_authorization_required());
        }
        Ok(())
    }

    fn finish_pending_rotation(&mut self) -> Result<String> {
        self.check_refresh_owner()?;
        let pending = self
            .isolated_grant
            .as_ref()
            .and_then(|grant| grant.pending.as_ref())
            .filter(|tokens| tokens.expires_at > now())
            .ok_or_else(isolated_authorization_required)?;
        let header = format!("Bearer {}", pending.bearer);
        // A one-shot provisioner can repeat this read within the original deadline.
        // A resident worker retains the response for its next step on transient failure.
        let verified = match self.account_matches_with(&header) {
            Err(error)
                if error.is::<std::io::Error>()
                    || error
                        .downcast_ref::<TransportFailure>()
                        .is_some_and(|e| e.retryable && e.retry_after_seconds.is_none()) =>
            {
                self.check_refresh_owner()?;
                self.account_matches_with(&header)?
            }
            other => other?,
        };
        if !verified {
            return Err(isolated_authorization_required());
        }
        self.check_refresh_owner()?;
        let grant = self
            .isolated_grant
            .as_mut()
            .ok_or_else(isolated_authorization_required)?;
        grant.install_pending()?;
        let pending = grant
            .pending
            .take()
            .ok_or_else(isolated_authorization_required)?;
        self.credentials.access_token = pending.bearer;
        self.credentials.refresh_token = pending.refresh;
        self.credentials.expires_at = pending.expires_at;
        Ok(header)
    }

    pub(super) fn rotation_pending(&self) -> bool {
        self.isolated_grant
            .as_ref()
            .is_some_and(|grant| grant.pending.is_some())
    }

    fn verify_isolated_bearer(&self) -> Result<()> {
        if self.credentials.expires_at <= now() + 60 {
            return Err(isolated_authorization_required());
        }
        let response = self
            .bounded(self.agent.post(&self.token_info_url))?
            .header(
                "Authorization",
                format!("Bearer {}", self.credentials.access_token),
            )
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send_empty()
            .map_err(|_| anyhow::anyhow!("Drive token information unavailable"))?;
        if matches!(response.status().as_u16(), 400 | 401) {
            return Err(isolated_authorization_required());
        }
        let info = json_response(response)?;
        let expires = info["expires_in"]
            .as_u64()
            .or_else(|| info["expires_in"].as_str()?.parse().ok());
        if info["aud"].as_str() != Some(self.credentials.client_id.as_str())
            || !info["scope"]
                .as_str()
                .is_some_and(|s| s.split_whitespace().eq([APP_SCOPE]))
            || !expires.is_some_and(|v| (1..=86_400).contains(&v))
        {
            return Err(isolated_authorization_required());
        }
        Ok(())
    }
    fn metadata(&mut self, id_value: &str) -> Result<RemoteFile> {
        id(id_value)?;
        let token = self.token()?;
        let value = json_response(
            self.bounded(self.agent.get(format!("{}/files/{}", self.api, id_value)))?
                .query("fields", "id,appProperties,trashed")
                .header("Authorization", token)
                .call()
                .map_err(|_| anyhow::anyhow!("Drive metadata transport failed"))?,
        )?;
        serde_json::from_value(value).map_err(|_| InvalidRemoteData.into())
    }
    fn verify_existing(&mut self, id: &str, tag: &Tag, reference: &ObjectRef) -> Result<()> {
        let existing = self.metadata(id)?;
        ensure!(
            !existing.trashed && existing.tag()? == *tag,
            "Drive allocated identity collision"
        );
        self.verify(id, reference)?;
        Ok(())
    }
    pub(super) fn safe_session(&self, uri: &str) -> Result<()> {
        let parsed: ureq::http::Uri = uri
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid private upload location"))?;
        #[cfg(test)]
        {
            let fixture: ureq::http::Uri = self.api.parse()?;
            if fixture.host() == Some("127.0.0.1")
                && parsed.scheme_str() == Some("http")
                && parsed.authority() == fixture.authority()
                && parsed.path().starts_with("/upload/drive/v3/")
            {
                return Ok(());
            }
        }
        ensure!(
            parsed.scheme_str() == Some("https")
                && parsed.host() == Some("www.googleapis.com")
                && parsed.port_u16().is_none()
                && parsed.path().starts_with("/upload/drive/v3/"),
            "untrusted upload location refused"
        );
        Ok(())
    }
    fn account_matches(&mut self) -> Result<bool> {
        let token = self.token()?;
        self.account_matches_with(&token)
    }
    fn account_matches_with(&self, token: &str) -> Result<bool> {
        let value = json_response(
            self.bounded(self.agent.get(format!("{}/about", self.api)))?
                .query("fields", "user(permissionId)")
                .header("Authorization", token)
                .call()
                .map_err(response_read_error)?,
        )?;
        Ok(value.pointer("/user/permissionId").and_then(Value::as_str)
            == Some(self.credentials.account_permission_id.as_str()))
    }
    pub(super) fn authorize_grant(&mut self, binding: &str) -> Result<()> {
        if !self.original_grant_present(binding) || !self.account_matches()? {
            return Err(TransportFailure {
                status: 403,
                retry_after_seconds: None,
                retryable: false,
                authorization_required: true,
            }
            .into());
        }
        Ok(())
    }
    pub(super) fn qualify_isolated_grant(
        &mut self,
        binding: &str,
        store: &std::sync::Arc<super::Store>,
        config: &std::path::Path,
        expected: &super::sync::mode::SyncModeToken,
    ) -> Result<()> {
        if self.isolated_grant.is_none() {
            let revision = self.load_isolated_grant(binding, store)?;
            let historical = store.sync_mode_snapshot()?.token != *expected;
            #[cfg(not(target_os = "linux"))]
            let _ = config;
            #[cfg(target_os = "linux")]
            let writer = if historical {
                None
            } else {
                Some(Box::new(
                    crate::mode_maintenance::RefreshWriter::pin(store, config, expected, &revision)
                        .ok_or_else(isolated_authorization_required)?,
                ))
            };
            self.isolated_grant = Some(IsolatedGrant {
                #[cfg(target_os = "linux")]
                writer,
                revision,
                read_only: historical,
                pending: None,
            });
            if !historical {
                self.credentials.expires_at = 0;
            }
        }
        self.authorize_bound_isolated_grant(binding)
    }

    pub(super) fn qualify_isolated_read(
        &mut self,
        binding: &str,
        store: &super::Store,
    ) -> Result<()> {
        let revision = self.load_isolated_grant(binding, store)?;
        self.isolated_grant = Some(IsolatedGrant {
            revision,
            read_only: true,
            pending: None,
            #[cfg(target_os = "linux")]
            writer: None,
        });
        self.authorize_bound_isolated_grant(binding)
    }

    fn load_isolated_grant(&mut self, binding: &str, store: &super::Store) -> Result<String> {
        if self.credential_path != store.paths.credentials.join("drive.json") {
            return Err(isolated_authorization_required());
        }
        let raw = read_secret_file(&self.credential_path)
            .map_err(|_| isolated_authorization_required())?;
        let credentials: Credentials =
            parse(&raw).map_err(|_| isolated_authorization_required())?;
        credentials
            .validate()
            .map_err(|_| isolated_authorization_required())?;
        if credentials.binding_digest() != binding
            || credentials.refresh_token.is_empty()
            || credentials.scopes != [APP_SCOPE]
        {
            return Err(isolated_authorization_required());
        }
        self.check_registration(&credentials)?;
        self.credentials = credentials;
        Ok(digest(&raw))
    }

    fn authorize_bound_isolated_grant(&mut self, binding: &str) -> Result<()> {
        if self
            .isolated_grant
            .as_ref()
            .is_some_and(|grant| grant.read_only)
        {
            if !self.original_grant_present(binding) {
                return Err(isolated_authorization_required());
            }
            self.verify_isolated_bearer()?;
        }
        self.authorize_grant(binding)
    }
    pub(super) fn original_grant_present(&self, binding: &str) -> bool {
        self.binding_digest() == binding
            && read_secret_file(&self.credential_path).is_ok_and(|raw| {
                self.isolated_grant
                    .as_ref()
                    .is_none_or(|grant| digest(&raw) == grant.revision)
                    && parse::<Credentials>(&raw).is_ok_and(|credentials| {
                        credentials.validate().is_ok()
                            && credentials.binding_digest() == binding
                            && self.check_registration(&credentials).is_ok()
                    })
            })
    }
    pub(super) fn observe_isolated_root(
        &mut self,
        id_value: &str,
        properties: &BTreeMap<String, String>,
    ) -> Result<bool> {
        match self.isolated_file_size(id_value, properties)? {
            Some(0) => Ok(true),
            Some(_) => Err(InvalidRemoteData.into()),
            None => Ok(false),
        }
    }

    fn isolated_file_size(
        &mut self,
        id_value: &str,
        properties: &BTreeMap<String, String>,
    ) -> Result<Option<u64>> {
        id(id_value)?;
        validate_properties(properties)?;
        let token = self.token()?;
        let response = self
            .bounded(self.agent.get(format!("{}/files/{}", self.api, id_value)))?
            .query("fields", "id,appProperties,trashed,spaces,mimeType,size")
            .header("Authorization", token)
            .call()
            .map_err(|_| anyhow::anyhow!("Drive root observation failed"))?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        let value = json_response(response)?;
        let existing: RemoteFile =
            serde_json::from_value(value.clone()).map_err(|_| InvalidRemoteData)?;
        if existing.id != id_value
            || existing.trashed
            || existing.app_properties != *properties
            || value["spaces"] != json!(["appDataFolder"])
            || value["mimeType"] != "application/octet-stream"
        {
            return Err(InvalidRemoteData.into());
        }
        let size = value["size"].as_str().ok_or(InvalidRemoteData)?;
        let bytes = size.parse::<u64>().map_err(|_| InvalidRemoteData)?;
        if bytes.to_string() != size {
            return Err(InvalidRemoteData.into());
        }
        Ok(Some(bytes))
    }

    pub(super) fn read_isolated_marker(
        &mut self,
        id: &str,
        properties: &BTreeMap<String, String>,
        expected_sha256: &str,
    ) -> Result<Vec<u8>> {
        use super::recovery::isolated_backup::MAX_MARKER;

        let size = self
            .isolated_file_size(id, properties)?
            .ok_or(InvalidRemoteData)?;
        if !(1..=MAX_MARKER).contains(&size) {
            return Err(InvalidRemoteData.into());
        }
        let bytes = self.download(id, size)?;
        if bytes.len() as u64 != size || digest(&bytes) != expected_sha256 {
            return Err(InvalidRemoteData.into());
        }
        Ok(bytes)
    }

    pub(super) fn stream_isolated_object(
        &mut self,
        id: &str,
        properties: &BTreeMap<String, String>,
        reference: &ObjectRef,
        output: impl std::io::Write,
    ) -> Result<()> {
        if self.isolated_file_size(id, properties)? != Some(reference.bytes) {
            return Err(InvalidRemoteData.into());
        }
        let mut response = self.media_response(id)?;
        if response
            .body()
            .content_length()
            .is_some_and(|bytes| bytes != reference.bytes)
        {
            return Err(InvalidRemoteData.into());
        }
        files::verify_stream(response.body_mut().as_reader(), output, reference)
    }
    pub(super) fn create_isolated_root(
        &mut self,
        candidate: &str,
        properties: &BTreeMap<String, String>,
        before_send: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        id(candidate)?;
        validate_properties(properties)?;
        let bytes = serde_json::to_vec(&json!({
            "id":candidate,"name":"buddy-isolated-root","mimeType":"application/octet-stream",
            "parents":["appDataFolder"],"appProperties":properties
        }))?;
        let token = self.token()?;
        before_send(self)?;
        if let Some(mut response) = self.send_slot_request(&token, bytes)? {
            let status = response.status().as_u16();
            if status != 409 && !(500..600).contains(&status) {
                check(&mut response)?;
            }
        }
        Ok(())
    }
    pub(super) fn list_properties(
        &mut self,
        properties: &BTreeMap<String, String>,
        page: Option<&str>,
    ) -> Result<Page<RemoteFile>> {
        validate_properties(properties)?;
        let clauses = properties
            .iter()
            .map(|(key, value)| format!("appProperties has {{ key='{key}' and value='{value}' }}"))
            .collect::<Vec<_>>()
            .join(" and ");
        self.list_bound(page, Some(&format!("trashed = false and {clauses}")))
    }
    pub(super) fn read_immutable(
        &mut self,
        id: &str,
        properties: &BTreeMap<String, String>,
        reference: Option<&ObjectRef>,
    ) -> Result<bool> {
        validate_properties(properties)?;
        let existing = match self.metadata(id) {
            Ok(file) => file,
            Err(error)
                if error
                    .downcast_ref::<TransportFailure>()
                    .is_some_and(|error| error.status == 404) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        if existing.id != id || existing.trashed || existing.app_properties != *properties {
            return Err(InvalidRemoteData.into());
        }
        if let Some(reference) = reference {
            let mut response = self.media_response(id)?;
            let length = response.body().content_length();
            if length.is_some_and(|length| length != reference.bytes) {
                return Err(InvalidRemoteData.into());
            }
            files::verify_reader(response.body_mut().as_reader(), reference).map_err(|error| {
                if error.is::<std::io::Error>() {
                    error
                } else {
                    InvalidRemoteData.into()
                }
            })?;
        }
        Ok(true)
    }
    pub(super) fn upload_immutable(
        &mut self,
        id_value: &str,
        properties: &BTreeMap<String, String>,
        bytes: &mut files::Source,
        session: &mut UploadSession,
        before_send: impl Fn(&Self) -> Result<()>,
    ) -> Result<UploadProgress> {
        id(id_value)?;
        validate_properties(properties)?;
        ensure!(
            properties.get("sha256") == Some(&bytes.reference().sha256),
            "upload identity mismatch"
        );
        self.upload_bound(
            id_value,
            properties,
            bytes,
            session,
            (&before_send, &|drive, id, reference| {
                ensure!(
                    drive.read_immutable(id, properties, Some(reference))?,
                    "Drive create outcome unknown"
                );
                Ok(())
            }),
        )
    }
    fn media_response(&mut self, id_value: &str) -> Result<ureq::http::Response<ureq::Body>> {
        id(id_value)?;
        let token = self.token()?;
        let mut response = self
            .bounded(self.agent.get(format!("{}/files/{}", self.api, id_value)))?
            .query("alt", "media")
            .header("Authorization", token)
            .call()
            .map_err(|_| anyhow::anyhow!("Drive streaming verification failed"))?;
        check(&mut response)?;
        Ok(response)
    }
    fn list_bound(&mut self, page: Option<&str>, query: Option<&str>) -> Result<Page<RemoteFile>> {
        let token = self.token()?;
        let mut request = self
            .bounded(self.agent.get(format!("{}/files", self.api)))?
            .query("spaces", "appDataFolder")
            .query("pageSize", "100")
            .query(
                "fields",
                "files(id,appProperties,trashed),nextPageToken,incompleteSearch",
            )
            .header("Authorization", token);
        if let Some(query) = query {
            request = request.query("q", query);
        }
        if let Some(page) = page {
            request = request.query("pageToken", page);
        }
        let value = json_response(
            request
                .call()
                .map_err(|_| anyhow::anyhow!("Drive listing failed"))?,
        )?;
        if !matches!(
            value.get("incompleteSearch"),
            None | Some(Value::Bool(false))
        ) {
            return Err(InvalidRemoteData.into());
        }
        let items =
            serde_json::from_value(value["files"].clone()).map_err(|_| InvalidRemoteData)?;
        let next = match value.get("nextPageToken") {
            None | Some(Value::Null) => None,
            Some(Value::String(token)) => Some(token.clone()),
            _ => return Err(InvalidRemoteData.into()),
        };
        Ok(Page {
            items,
            next,
            checkpoint: None,
        })
    }

    fn upload_bound(
        &mut self,
        id_value: &str,
        properties: &BTreeMap<String, String>,
        bytes: &mut files::Source,
        session: &mut UploadSession,
        (before_send, verify): UploadChecks<'_>,
    ) -> Result<UploadProgress> {
        let token = self.token()?;
        let metadata = json!({"id":id_value,"name":bytes.reference().sha256,"parents":["appDataFolder"],"appProperties":properties});
        if bytes.len() <= CHUNK {
            let (content_type, body) =
                Self::small_upload_request(&metadata, &bytes.chunk(0, bytes.len())?);
            before_send(self)?;
            let mut response = self.send_small_upload(&token, &content_type, body)?;
            if response.status().as_u16() != 409 {
                check(&mut response)?;
            }
            verify(self, id_value, &bytes.reference())?;
            return Ok(UploadProgress::Complete);
        }
        if session.uri.is_none() {
            before_send(self)?;
            let mut response = self
                .bounded(self.agent.post(format!("{}/files", self.upload_api)))?
                .query("uploadType", "resumable")
                .header("Authorization", token)
                .header("X-Upload-Content-Type", "application/octet-stream")
                .header("X-Upload-Content-Length", bytes.len().to_string())
                .send_json(metadata)
                .map_err(|_| anyhow::anyhow!("Drive session creation outcome unknown"))?;
            if response.status().as_u16() == 409 {
                verify(self, id_value, &bytes.reference())?;
                return Ok(UploadProgress::Complete);
            }
            check(&mut response)?;
            let uri = response
                .headers()
                .get("location")
                .and_then(|h| h.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("missing private upload location"))?
                .to_owned();
            self.safe_session(&uri)?;
            session.uri = Some(uri);
            session.offset = 0;
            return Ok(UploadProgress::Pending);
        }
        let uri = session.uri.as_ref().unwrap();
        self.safe_session(uri)?;
        let mut response = self
            .bounded(self.agent.put(uri))?
            .header("Authorization", &token)
            .header("Content-Range", format!("bytes */{}", bytes.len()))
            .send_empty()
            .map_err(|_| anyhow::anyhow!("Drive upload status failed"))?;
        match response.status().as_u16() {
            200 | 201 => {
                verify(self, id_value, &bytes.reference())?;
                return Ok(UploadProgress::Complete);
            }
            404 => {
                *session = UploadSession::default();
                return Ok(UploadProgress::Expired);
            }
            308 => (),
            _ => check(&mut response)?,
        }
        let offset = match response.headers().get("range") {
            None => 0,
            Some(value) => value
                .to_str()
                .ok()
                .and_then(|s| s.strip_prefix("bytes=0-"))
                .and_then(|s| s.parse::<usize>().ok())
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| anyhow::anyhow!("invalid upload offset"))?,
        };
        ensure!(offset < bytes.len(), "invalid upload progress");
        let end = (offset + CHUNK).min(bytes.len());
        let chunk = bytes.chunk(offset, end - offset)?;
        before_send(self)?;
        let mut response = self
            .bounded(self.agent.put(uri))?
            .header("Authorization", token)
            .header(
                "Content-Range",
                format!("bytes {}-{}/{}", offset, end - 1, bytes.len()),
            )
            .send(chunk)
            .map_err(|_| anyhow::anyhow!("Drive chunk outcome unknown"))?;
        match response.status().as_u16() {
            200 | 201 => {
                verify(self, id_value, &bytes.reference())?;
                Ok(UploadProgress::Complete)
            }
            308 => {
                session.offset = end as u64;
                Ok(UploadProgress::Pending)
            }
            404 => {
                *session = UploadSession::default();
                Ok(UploadProgress::Expired)
            }
            _ => {
                check(&mut response)?;
                anyhow::bail!("unexpected upload response")
            }
        }
    }
}

impl DriveTransport for GoogleDrive {
    fn authorize(&mut self, collection: Uuid) -> Result<()> {
        ensure!(
            collection == self.credentials.collection,
            "Drive collection binding mismatch"
        );
        ensure!(self.account_matches()?, "Drive account binding mismatch");
        Ok(())
    }
    fn start_token(&mut self) -> Result<String> {
        let token = self.token()?;
        let value = json_response(
            self.bounded(
                self.agent
                    .get(format!("{}/changes/startPageToken", self.api)),
            )?
            .header("Authorization", token)
            .call()
            .map_err(|_| anyhow::anyhow!("Drive token discovery failed"))?,
        )?;
        value["startPageToken"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("missing change token"))
    }
    fn list(&mut self, page: Option<&str>) -> Result<Page<RemoteFile>> {
        self.list_bound(page, None)
    }
    fn changes(&mut self, page: &str) -> Result<Page<Change>> {
        let token = self.token()?;
        let value=json_response(self.bounded(self.agent.get(format!("{}/changes",self.api)))?.query("spaces","appDataFolder").query("pageToken",page).query("includeRemoved","true").query("pageSize","100").query("fields","changes(fileId,removed,file(id,appProperties,trashed)),nextPageToken,newStartPageToken").header("Authorization",token).call().map_err(|_|anyhow::anyhow!("Drive changes failed"))?)?;
        Ok(Page {
            items: serde_json::from_value(value["changes"].clone())
                .map_err(|_| anyhow::anyhow!("invalid Drive change page"))?,
            next: value["nextPageToken"].as_str().map(str::to_owned),
            checkpoint: value["newStartPageToken"].as_str().map(str::to_owned),
        })
    }
    fn download(&mut self, id_value: &str, limit: u64) -> Result<Vec<u8>> {
        id(id_value)?;
        ensure!(limit <= MAX_MEDIA, "Drive download exceeds supported bound");
        let token = self.token()?;
        let mut response = self
            .bounded(self.agent.get(format!("{}/files/{}", self.api, id_value)))?
            .query("alt", "media")
            .header("Authorization", token)
            .call()
            .map_err(|_| anyhow::anyhow!("Drive download failed"))?;
        check(&mut response)?;
        let bytes = response
            .body_mut()
            .with_config()
            // ureq's LimitReader refuses the next EOF read once its allowance
            // is exhausted. Permit one probe byte, then enforce our real bound
            // so an exactly-sized object succeeds and an oversized one fails.
            .limit(limit + 1)
            .read_to_vec()
            .map_err(|_| anyhow::anyhow!("Drive bounded download failed"))?;
        ensure!(
            bytes.len() as u64 <= limit,
            "Drive download exceeds requested bound"
        );
        Ok(bytes)
    }
    fn download_to(
        &mut self,
        id_value: &str,
        reference: &ObjectRef,
        path: &std::path::Path,
    ) -> Result<()> {
        id(id_value)?;
        let token = self.token()?;
        let mut response = self
            .bounded(self.agent.get(format!("{}/files/{}", self.api, id_value)))?
            .query("alt", "media")
            .header("Authorization", token)
            .call()
            .map_err(|_| anyhow::anyhow!("Drive streaming download failed"))?;
        check(&mut response)?;
        files::copy_verified(path, response.body_mut().as_reader(), reference)
    }
    fn verify(&mut self, id_value: &str, reference: &ObjectRef) -> Result<()> {
        let mut response = self.media_response(id_value)?;
        files::verify_reader(response.body_mut().as_reader(), reference)
    }
    fn allocate(&mut self) -> Result<String> {
        let token = self.token()?;
        let value = json_response(
            self.bounded(self.agent.get(format!("{}/files/generateIds", self.api)))?
                .query("count", "1")
                .query("space", "appDataFolder")
                .query("type", "files")
                .header("Authorization", token)
                .call()
                .map_err(|_| anyhow::anyhow!("Drive ID allocation failed"))?,
        )?;
        let value = value["ids"][0]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing allocated ID"))?
            .to_owned();
        id(&value)?;
        Ok(value)
    }
    fn upload(
        &mut self,
        id_value: &str,
        tag: &Tag,
        bytes: &mut files::Source,
        session: &mut UploadSession,
    ) -> Result<UploadProgress> {
        id(id_value)?;
        tag.validate()?;
        ensure!(
            bytes.reference().sha256 == tag.sha256 && bytes.len() as u64 <= MAX_MEDIA,
            "upload identity mismatch"
        );
        self.upload_bound(
            id_value,
            &tag.properties(),
            bytes,
            session,
            (&|_| Ok(()), &|drive, id, reference| {
                drive.verify_existing(id, tag, reference)
            }),
        )
    }
}

#[cfg(test)]
#[path = "drive_tests.rs"]
mod tests;
