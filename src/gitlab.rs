use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LINK, RETRY_AFTER};
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_MAX_RETRY_AFTER: Duration = Duration::from_secs(10);
const MAX_RETRIES: usize = 2;
const MAX_REDIRECTS: usize = 5;
const MAX_PAGES: usize = 100;
const MAX_RESPONSE_BYTES: u64 = 10 * 1024 * 1024;
const PER_PAGE: u32 = 100;
const PRIVATE_TOKEN_HEADER: HeaderName = HeaderName::from_static("private-token");

/// GitLab user identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: u64,
    pub username: String,
}

/// GitLab resource kind tracked in the inbox.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    #[default]
    Issue,
    MergeRequest,
}

impl ResourceKind {
    /// Returns the GitLab REST API v4 path segment for this resource kind.
    pub const fn api_segment(self) -> &'static str {
        match self {
            Self::Issue => "issues",
            Self::MergeRequest => "merge_requests",
        }
    }

    /// Returns a human-readable label for this resource kind.
    pub const fn display(self) -> &'static str {
        match self {
            Self::Issue => "Issue",
            Self::MergeRequest => "Merge request",
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display())
    }
}

/// Normalized GitLab To-Do event (issue `assigned`/`mentioned`/`directly_addressed`
/// or merge request `mentioned`/`directly_addressed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub id: u64,
    pub project_id: u64,
    #[serde(default)]
    pub kind: ResourceKind,
    pub iid: u64,
    pub title: String,
    pub action: String,
    pub created_at: String,
}

/// GitLab issue or merge request details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub iid: u64,
    #[serde(default)]
    pub project_id: Option<u64>,
    #[serde(default)]
    pub moved_to_id: Option<u64>,
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    pub web_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub labels: Vec<String>,
    pub author: User,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub assignees: Vec<User>,
}

/// Non-system discussion note on a GitLab issue or merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    pub author: User,
}

/// Blocking GitLab REST API v4 client.
#[derive(Clone)]
pub struct GitLab {
    client: Client,
    writer: Client,
    api_base: Url,
    origin: OriginKey,
    token: HeaderValue,
    request_timeout: Duration,
    total_timeout: Duration,
    max_retry_after: Duration,
}

#[derive(Debug)]
pub(crate) struct CommentRejected(StatusCode);

impl fmt::Display for CommentRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GitLab rejected the comment with HTTP {}", self.0)
    }
}

impl std::error::Error for CommentRejected {}

impl fmt::Debug for GitLab {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitLab")
            .field("api_base", &self.api_base.as_str())
            .field("token", &"[REDACTED]")
            .field("request_timeout", &self.request_timeout)
            .field("total_timeout", &self.total_timeout)
            .finish()
    }
}

impl GitLab {
    /// Creates a new GitLab API v4 client.
    ///
    /// Enforces HTTPS or HTTP numeric loopback (`127.0.0.0/8`, `[::1]`) base URLs,
    /// rejects credentials/queries/fragments in the base URL, blocks cross-origin
    /// redirects, and attaches the token exclusively via the sensitive `PRIVATE-TOKEN` header.
    pub fn new(base: &str, token: &str) -> Result<Self> {
        Self::with_timeouts(
            base,
            token,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_TOTAL_TIMEOUT,
            DEFAULT_MAX_RETRY_AFTER,
        )
    }

    fn with_timeouts(
        base: &str,
        token: &str,
        connect_timeout: Duration,
        request_timeout: Duration,
        total_timeout: Duration,
        max_retry_after: Duration,
    ) -> Result<Self> {
        ensure!(!token.trim().is_empty(), "GitLab token must not be empty");
        ensure!(
            !token.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0),
            "GitLab token contains invalid header characters"
        );
        let mut token_header = HeaderValue::from_str(token)
            .map_err(|_| anyhow!("GitLab token contains invalid HTTP header characters"))?;
        token_header.set_sensitive(true);

        let (api_base, is_loopback) = parse_and_validate_base_url(base)?;
        let origin = OriginKey::from_url(&api_base)?;

        let redirect_origin = origin.clone();
        let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error(RedirectBlocked::TooManyRedirects);
            }
            let target = attempt.url();
            if !target.username().is_empty() || target.password().is_some() {
                return attempt.error(RedirectBlocked::CredentialsInUrl);
            }
            if !redirect_origin.matches(target) {
                return attempt.error(RedirectBlocked::CrossOrigin);
            }
            attempt.follow()
        });

        let builder = || {
            let builder = Client::builder()
                .connect_timeout(connect_timeout)
                .timeout(request_timeout)
                .user_agent("gitbot/0.1");
            if is_loopback {
                builder.no_proxy()
            } else {
                builder
            }
        };
        let client = builder()
            .redirect(redirect_policy)
            .build()
            .context("failed to initialize GitLab HTTP client")?;
        let writer = builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .context("failed to initialize GitLab write client")?;

        Ok(Self {
            client,
            writer,
            api_base,
            origin,
            token: token_header,
            request_timeout,
            total_timeout,
            max_retry_after,
        })
    }

    /// Returns the authenticated GitLab user (`GET /api/v4/user`).
    pub fn user(&self) -> Result<User> {
        let url = self.endpoint("user")?;
        let deadline = Instant::now() + self.total_timeout;
        let response = self.get_with_retry(&url, deadline)?;
        decode_json(response, &url)
    }

    /// Returns pending To-Dos filtered to issue `assigned`/`mentioned`/`directly_addressed`
    /// and merge request `mentioned`/`directly_addressed`.
    pub fn todos(&self) -> Result<Vec<Todo>> {
        let mut url = self.endpoint("todos")?;
        url.query_pairs_mut()
            .append_pair("state", "pending")
            .append_pair("per_page", &PER_PAGE.to_string());

        let raw_items: Vec<RawTodo> = self.get_paginated(url)?;
        let mut todos = Vec::with_capacity(raw_items.len());
        for raw in raw_items {
            let kind = match (raw.target_type.as_str(), raw.action_name.as_str()) {
                ("Issue", "assigned" | "mentioned" | "directly_addressed") => ResourceKind::Issue,
                ("MergeRequest", "mentioned" | "directly_addressed") => ResourceKind::MergeRequest,
                _ => continue,
            };
            if let Some(state) = raw.state.as_deref()
                && state != "pending"
            {
                continue;
            }

            let project_id = raw.project["id"]
                .as_u64()
                .or_else(|| raw.target["project_id"].as_u64())
                .ok_or_else(|| anyhow!("GitLab todo {} is missing project id", raw.id))?;
            let iid = raw.target["iid"].as_u64().ok_or_else(|| {
                anyhow!(
                    "GitLab todo {} is missing target {} iid",
                    raw.id,
                    kind.display().to_ascii_lowercase()
                )
            })?;
            let title = raw.target["title"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .unwrap_or(raw.body);

            todos.push(Todo {
                id: raw.id,
                project_id,
                kind,
                iid,
                title,
                action: raw.action_name,
                created_at: raw.created_at,
            });
        }
        Ok(todos)
    }

    /// Fetches a single issue or merge request (`GET /api/v4/projects/:project/{issues|merge_requests}/:iid`).
    pub fn target(&self, kind: ResourceKind, project: u64, iid: u64) -> Result<Issue> {
        let segment = kind.api_segment();
        let url = self.endpoint(&format!("projects/{project}/{segment}/{iid}"))?;
        let deadline = Instant::now() + self.total_timeout;
        let response = self.get_with_retry(&url, deadline)?;
        decode_json(response, &url)
    }

    /// Fetches a single issue (`GET /api/v4/projects/:project/issues/:iid`).
    pub fn issue(&self, project: u64, iid: u64) -> Result<Issue> {
        self.target(ResourceKind::Issue, project, iid)
    }

    /// Fetches chronological non-system notes on an issue or merge request across all pages.
    pub fn target_notes(&self, kind: ResourceKind, project: u64, iid: u64) -> Result<Vec<Note>> {
        let segment = kind.api_segment();
        let mut url = self.endpoint(&format!("projects/{project}/{segment}/{iid}/notes"))?;
        url.query_pairs_mut()
            .append_pair("sort", "asc")
            .append_pair("order_by", "created_at")
            .append_pair("per_page", &PER_PAGE.to_string());

        let raw_notes: Vec<RawNote> = self.get_paginated(url)?;
        Ok(raw_notes
            .into_iter()
            .filter(|note| !note.system)
            .map(|note| Note {
                body: note.body,
                author: note.author,
            })
            .collect())
    }

    /// Fetches chronological non-system notes on an issue across all pages.
    pub fn notes(&self, project: u64, iid: u64) -> Result<Vec<Note>> {
        self.target_notes(ResourceKind::Issue, project, iid)
    }

    /// Fetches all label names defined on a project across all pages.
    pub fn labels(&self, project: u64) -> Result<Vec<String>> {
        let mut url = self.endpoint(&format!("projects/{project}/labels"))?;
        url.query_pairs_mut()
            .append_pair("per_page", &PER_PAGE.to_string());

        let raw_labels: Vec<RawLabel> = self.get_paginated(url)?;
        Ok(raw_labels.into_iter().map(|label| label.name).collect())
    }

    /// Posts a comment to an issue or merge request
    /// (`POST /api/v4/projects/:project/{issues|merge_requests}/:iid/notes`).
    ///
    /// Never retries automatically so an ambiguous timeout cannot duplicate a comment.
    pub fn add_target_comment(
        &self,
        kind: ResourceKind,
        project: u64,
        iid: u64,
        body: &str,
    ) -> Result<()> {
        ensure!(!body.trim().is_empty(), "comment body must not be empty");
        let segment = kind.api_segment();
        let url = self.endpoint(&format!("projects/{project}/{segment}/{iid}/notes"))?;
        let payload = CreateNotePayload { body };
        let response = self.send_mutation(Method::POST, &url, &payload)?;
        if matches!(
            response.status().as_u16(),
            400 | 401 | 403 | 404 | 422 | 429
        ) {
            return Err(CommentRejected(response.status()).into());
        }
        ensure_success(Method::POST, &url, &response)?;
        ensure!(
            response.status() == StatusCode::CREATED,
            "Expected HTTP 201 from the GitLab notes API"
        );
        #[derive(Deserialize)]
        struct Created {
            id: u64,
        }
        let created: Created = decode_json(response, &url)?;
        ensure!(created.id > 0, "GitLab did not confirm a valid comment ID");
        Ok(())
    }

    /// Posts a comment to an issue (`POST /api/v4/projects/:project/issues/:iid/notes`).
    ///
    /// Never retries automatically so an ambiguous timeout cannot duplicate a comment.
    pub fn add_comment(&self, project: u64, iid: u64, body: &str) -> Result<()> {
        self.add_target_comment(ResourceKind::Issue, project, iid, body)
    }

    /// Applies incremental label additions/removals on an issue or merge request
    /// (`PUT /api/v4/projects/:project/{issues|merge_requests}/:iid`).
    pub fn set_target_labels(
        &self,
        kind: ResourceKind,
        project: u64,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<Option<Vec<String>>> {
        if add.is_empty() && remove.is_empty() {
            return Ok(None);
        }
        validate_label_list(add)?;
        validate_label_list(remove)?;

        let segment = kind.api_segment();
        let url = self.endpoint(&format!("projects/{project}/{segment}/{iid}"))?;
        let payload = UpdateLabelsPayload {
            add_labels: (!add.is_empty()).then(|| add.join(",")),
            remove_labels: (!remove.is_empty()).then(|| remove.join(",")),
        };
        let response = self.send_mutation(Method::PUT, &url, &payload)?;
        ensure_success(Method::PUT, &url, &response)?;
        #[derive(Deserialize)]
        struct Updated {
            project_id: u64,
            iid: u64,
            labels: Vec<String>,
        }
        let updated: Updated = decode_json(response, &url)?;
        ensure!(
            updated.project_id == project && updated.iid == iid,
            "GitLab returned an unexpected {} after updating labels",
            kind.display().to_ascii_lowercase()
        );
        ensure!(
            add.iter().all(|label| updated.labels.contains(label))
                && remove.iter().all(|label| !updated.labels.contains(label)),
            "GitLab did not confirm the approved label changes"
        );
        Ok(Some(updated.labels))
    }

    /// Applies incremental label additions/removals on an issue (`PUT /api/v4/projects/:project/issues/:iid`).
    pub fn set_labels(
        &self,
        project: u64,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<Option<Vec<String>>> {
        self.set_target_labels(ResourceKind::Issue, project, iid, add, remove)
    }

    pub(crate) fn update_target_metadata(
        &self,
        kind: ResourceKind,
        project: u64,
        iid: u64,
        add: &[String],
        remove: &[String],
        assignees: Option<Vec<u64>>,
    ) -> Result<Issue> {
        ensure!(
            !add.is_empty() || !remove.is_empty() || assignees.is_some(),
            "No metadata changes to apply"
        );
        ensure!(
            assignees
                .as_ref()
                .is_none_or(|ids| !ids.is_empty() && ids.iter().all(|id| *id > 0)),
            "Assignees must be positive GitLab user IDs and cannot clear existing assignees"
        );
        validate_label_list(add)?;
        validate_label_list(remove)?;
        let segment = kind.api_segment();
        let url = self.endpoint(&format!("projects/{project}/{segment}/{iid}"))?;
        let mut payload = serde_json::Map::new();
        if !add.is_empty() {
            payload.insert("add_labels".into(), add.join(",").into());
        }
        if !remove.is_empty() {
            payload.insert("remove_labels".into(), remove.join(",").into());
        }
        if let Some(ids) = &assignees {
            payload.insert("assignee_ids".into(), serde_json::json!(ids));
        }
        let response = self.send_mutation(Method::PUT, &url, &payload)?;
        ensure_success(Method::PUT, &url, &response)?;
        let updated: Issue = decode_json(response, &url)?;
        ensure!(
            updated.project_id == Some(project) && updated.iid == iid,
            "GitLab returned an unexpected item after editing metadata"
        );
        ensure!(
            add.iter().all(|label| updated.labels.contains(label))
                && remove.iter().all(|label| !updated.labels.contains(label))
                && assignees.as_ref().is_none_or(|ids| ids
                    .iter()
                    .all(|id| updated.assignees.iter().any(|user| user.id == *id))),
            "GitLab did not confirm the requested labels or assignees; refresh the item before retrying"
        );
        Ok(updated)
    }

    fn endpoint(&self, relative: &str) -> Result<Url> {
        let url = self
            .api_base
            .join(relative)
            .map_err(|_| anyhow!("failed to build GitLab API URL for {relative}"))?;
        ensure!(
            self.origin.matches(&url) && url.username().is_empty() && url.password().is_none(),
            "constructed GitLab API URL violated origin policy"
        );
        Ok(url)
    }

    fn get_paginated<T: for<'de> Deserialize<'de>>(&self, initial_url: Url) -> Result<Vec<T>> {
        let deadline = Instant::now() + self.total_timeout;
        let mut results = Vec::new();
        let mut current_url = initial_url.clone();
        let mut visited = HashSet::new();

        for page_index in 0..MAX_PAGES {
            ensure!(
                visited.insert(current_url.as_str().to_string()),
                "GitLab pagination loop detected on {}",
                sanitized_path(&current_url)
            );

            let response = self.get_with_retry(&current_url, deadline)?;
            let next_url =
                self.extract_next_page(&initial_url, &current_url, response.headers())?;
            let mut page_items: Vec<T> = decode_json(response, &current_url)?;
            results.append(&mut page_items);

            match next_url {
                Some(next) => {
                    if page_index + 1 >= MAX_PAGES {
                        bail!(
                            "GitLab pagination exceeded maximum of {MAX_PAGES} pages on {}",
                            sanitized_path(&initial_url)
                        );
                    }
                    current_url = next;
                }
                None => return Ok(results),
            }
        }

        bail!(
            "GitLab pagination exceeded maximum of {MAX_PAGES} pages on {}",
            sanitized_path(&initial_url)
        )
    }

    fn get_with_retry(&self, url: &Url, deadline: Instant) -> Result<Response> {
        let mut attempt = 0usize;
        loop {
            let remaining = remaining_budget(deadline, url)?;
            let timeout = remaining.min(self.request_timeout);

            let response = self
                .client
                .get(url.clone())
                .header(PRIVATE_TOKEN_HEADER, self.token.clone())
                .timeout(timeout)
                .send()
                .map_err(|err| sanitize_transport_error(Method::GET, url, err))?;

            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }

            let retry_after = parse_retry_after(response.headers());
            let retryable_status = matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
            );

            if retryable_status
                && attempt < MAX_RETRIES
                && let Some(wait) = retry_after
                && wait <= self.max_retry_after
            {
                let remaining_after = deadline.saturating_duration_since(Instant::now());
                if wait < remaining_after {
                    if !wait.is_zero() {
                        thread::sleep(wait);
                    }
                    attempt += 1;
                    continue;
                }
            }

            return Err(format_status_error(Method::GET, url, status, retry_after));
        }
    }

    fn send_mutation<B: Serialize + ?Sized>(
        &self,
        method: Method,
        url: &Url,
        body: &B,
    ) -> Result<Response> {
        self.writer
            .request(method.clone(), url.clone())
            .header(PRIVATE_TOKEN_HEADER, self.token.clone())
            .timeout(self.request_timeout)
            .json(body)
            .send()
            .map_err(|err| sanitize_transport_error(method, url, err))
    }

    fn extract_next_page(
        &self,
        initial_url: &Url,
        current_url: &Url,
        headers: &HeaderMap,
    ) -> Result<Option<Url>> {
        if let Some(link_target) = parse_next_link(headers) {
            let next_url = current_url
                .join(&link_target)
                .map_err(|_| anyhow!("GitLab returned an invalid pagination Link URL"))?;
            ensure!(
                next_url.username().is_empty() && next_url.password().is_none(),
                "GitLab pagination Link URL must not contain credentials"
            );
            ensure!(
                self.origin.matches(&next_url),
                "blocked cross-origin GitLab pagination Link redirect"
            );
            return Ok(Some(next_url));
        }

        if let Some(raw_next) = headers
            .get("x-next-page")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let next_page: u32 = raw_next
                .parse()
                .map_err(|_| anyhow!("GitLab returned invalid x-next-page header"))?;
            if next_page == 0 {
                return Ok(None);
            }
            let mut next_url = initial_url.clone();
            let preserved_pairs: Vec<(String, String)> = initial_url
                .query_pairs()
                .filter(|(k, _)| k != "page")
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            {
                let mut query = next_url.query_pairs_mut();
                query.clear();
                for (k, v) in preserved_pairs {
                    query.append_pair(&k, &v);
                }
                query.append_pair("page", &next_page.to_string());
            }
            return Ok(Some(next_url));
        }

        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OriginKey {
    scheme: String,
    host: String,
    port: u16,
}

impl OriginKey {
    fn from_url(url: &Url) -> Result<Self> {
        let host = url
            .host_str()
            .ok_or_else(|| anyhow!("GitLab URL is missing a host"))?
            .to_ascii_lowercase();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| anyhow!("GitLab URL uses an unsupported scheme"))?;
        Ok(Self {
            scheme: url.scheme().to_ascii_lowercase(),
            host,
            port,
        })
    }

    fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let Some(port) = url.port_or_known_default() else {
            return false;
        };
        self.scheme.eq_ignore_ascii_case(url.scheme())
            && self.host.eq_ignore_ascii_case(host)
            && self.port == port
    }
}

#[derive(Debug)]
enum RedirectBlocked {
    CrossOrigin,
    CredentialsInUrl,
    TooManyRedirects,
}

impl fmt::Display for RedirectBlocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CrossOrigin => write!(f, "blocked cross-origin redirect"),
            Self::CredentialsInUrl => write!(f, "blocked redirect containing credentials"),
            Self::TooManyRedirects => write!(f, "exceeded maximum redirect hops"),
        }
    }
}

impl std::error::Error for RedirectBlocked {}

#[derive(Deserialize)]
struct RawTodo {
    id: u64,
    #[serde(default)]
    project: serde_json::Value,
    #[serde(default)]
    action_name: String,
    #[serde(default)]
    target_type: String,
    #[serde(default)]
    target: serde_json::Value,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    body: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
}

#[derive(Deserialize)]
struct RawNote {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    body: String,
    author: User,
    #[serde(default)]
    system: bool,
}

#[derive(Deserialize)]
struct RawLabel {
    name: String,
}

#[derive(Serialize)]
struct CreateNotePayload<'a> {
    body: &'a str,
}

#[derive(Serialize)]
struct UpdateLabelsPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    add_labels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remove_labels: Option<String>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

pub(crate) fn canonical_instance(base: &str) -> Result<String> {
    let (api, _) = parse_and_validate_base_url(base)?;
    let api = api.as_str().trim_end_matches('/');
    let instance = api
        .strip_suffix("/api/v4")
        .context("Invalid GitLab API base path")?;
    // Keep the full API form if the instance's own subpath would look like an API suffix.
    Ok(if instance.ends_with("/api/v4") {
        api
    } else {
        instance
    }
    .to_owned())
}

fn parse_and_validate_base_url(base: &str) -> Result<(Url, bool)> {
    let mut url =
        Url::parse(base.trim()).map_err(|err| anyhow!("invalid GitLab base URL: {err}"))?;

    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "GitLab base URL must not contain credentials"
    );
    ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "GitLab base URL must not contain query parameters or fragments"
    );

    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("GitLab base URL must include a host"))?;
    let is_loopback = is_numeric_loopback(host);

    match url.scheme() {
        "https" => {}
        "http" if is_loopback => {}
        _ => bail!(
            "GitLab base URL must use HTTPS or an HTTP numeric loopback address (127.0.0.0/8 or [::1])"
        ),
    }

    let trimmed_path = url.path().trim_end_matches('/');
    let api_path = if trimmed_path.ends_with("/api/v4") {
        format!("{trimmed_path}/")
    } else if trimmed_path.is_empty() {
        "/api/v4/".to_string()
    } else {
        format!("{trimmed_path}/api/v4/")
    };
    url.set_path(&api_path);

    Ok((url, is_loopback))
}

fn is_numeric_loopback(host: &str) -> bool {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return ip.is_loopback();
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'))
        && let Ok(ip) = inner.parse::<Ipv6Addr>()
    {
        return ip.is_loopback();
    }
    false
}

fn validate_label_list(labels: &[String]) -> Result<()> {
    for label in labels {
        ensure!(!label.trim().is_empty(), "label name must not be empty");
        ensure!(
            !label.contains([',', '\n', '\r']),
            "label name must not contain commas or newlines"
        );
    }
    Ok(())
}

fn remaining_budget(deadline: Instant, url: &Url) -> Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    ensure!(
        !remaining.is_zero(),
        "GitLab API request to {} exceeded total time budget",
        sanitized_path(url)
    );
    Ok(remaining)
}

fn sanitized_path(url: &Url) -> &str {
    url.path()
}

fn sanitize_transport_error(method: Method, url: &Url, err: reqwest::Error) -> anyhow::Error {
    let is_timeout = err.is_timeout();
    let stripped = err.without_url();
    let path = sanitized_path(url);
    if is_timeout {
        anyhow::Error::new(stripped).context(format!("GitLab API {method} {path} timed out"))
    } else {
        anyhow::Error::new(stripped).context(format!("GitLab API {method} {path} request failed"))
    }
}

fn ensure_success(method: Method, url: &Url, response: &Response) -> Result<()> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let retry_after = parse_retry_after(response.headers());
    Err(format_status_error(method, url, status, retry_after))
}

fn format_status_error(
    method: Method,
    url: &Url,
    status: StatusCode,
    retry_after: Option<Duration>,
) -> anyhow::Error {
    let path = sanitized_path(url);
    match retry_after {
        Some(wait) => anyhow!(
            "GitLab API {method} {path} failed with HTTP {status} (Retry-After: {}s)",
            wait.as_secs()
        ),
        None => anyhow!("GitLab API {method} {path} failed with HTTP {status}"),
    }
}

fn decode_json<T: for<'de> Deserialize<'de>>(response: Response, url: &Url) -> Result<T> {
    let path = sanitized_path(url);
    let mut buf = Vec::new();
    let mut limited = response.take(MAX_RESPONSE_BYTES + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|err| anyhow!("failed to read GitLab API response body from {path}: {err}"))?;
    ensure!(
        (buf.len() as u64) <= MAX_RESPONSE_BYTES,
        "GitLab API response from {path} exceeded maximum size limit"
    );
    serde_json::from_slice(&buf)
        .map_err(|err| anyhow!("failed to decode GitLab API response from {path}: {err}"))
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let secs: u64 = raw.parse().ok()?;
    Some(Duration::from_secs(secs))
}

fn parse_next_link(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(LINK) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for entry in split_link_entries(raw) {
            let trimmed = entry.trim();
            let Some(rest) = trimmed.strip_prefix('<') else {
                continue;
            };
            let Some((target, params)) = rest.split_once('>') else {
                continue;
            };
            if link_has_rel_next(params) {
                return Some(target.trim().to_string());
            }
        }
    }
    None
}

fn split_link_entries(header: &str) -> Vec<&str> {
    let mut entries = Vec::new();
    let mut start = 0usize;
    let mut in_angles = false;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, ch) in header.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' if !in_angles => in_quotes = !in_quotes,
            '<' if !in_quotes => in_angles = true,
            '>' if !in_quotes => in_angles = false,
            ',' if !in_angles && !in_quotes => {
                entries.push(&header[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= header.len() {
        entries.push(&header[start..]);
    }
    entries
}

fn link_has_rel_next(params: &str) -> bool {
    for param in params.split(';') {
        let Some((key, val)) = param.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("rel") {
            continue;
        }
        let cleaned = val.trim().trim_matches('"');
        if cleaned
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("next"))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::Write;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        target: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    #[derive(Clone)]
    struct MockResponse {
        status: u16,
        reason: &'static str,
        headers: Vec<(String, String)>,
        body: String,
        delay: Duration,
    }

    impl MockResponse {
        fn json(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                reason: match status {
                    200 => "OK",
                    201 => "Created",
                    302 => "Found",
                    401 => "Unauthorized",
                    429 => "Too Many Requests",
                    503 => "Service Unavailable",
                    _ => "Status",
                },
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: body.into(),
                delay: Duration::ZERO,
            }
        }

        fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
            self.headers.push((name.into(), value.into()));
            self
        }

        fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }
    }

    struct MockServer {
        addr: SocketAddr,
        recorded: Arc<Mutex<Vec<RecordedRequest>>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MockServer {
        fn start(responses: Vec<MockResponse>) -> Self {
            Self::start_on("127.0.0.1:0", responses).expect("bind IPv4 loopback mock server")
        }

        fn start_on(bind_addr: &str, responses: Vec<MockResponse>) -> std::io::Result<Self> {
            let listener = TcpListener::bind(bind_addr)?;
            let addr = listener.local_addr()?;
            let recorded = Arc::new(Mutex::new(Vec::new()));
            let recorded_clone = Arc::clone(&recorded);
            let mut queue = VecDeque::from(responses);

            let handle = thread::spawn(move || {
                while let Some(resp) = queue.pop_front() {
                    let Ok((mut stream, _)) = listener.accept() else {
                        break;
                    };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let req = read_http_request(&mut stream);
                    recorded_clone.lock().unwrap().push(req);
                    if !resp.delay.is_zero() {
                        thread::sleep(resp.delay);
                    }
                    let _ = write_http_response(&mut stream, &resp);
                }
            });

            Ok(Self {
                addr,
                recorded,
                handle: Some(handle),
            })
        }

        fn base_url(&self) -> String {
            match self.addr {
                SocketAddr::V4(v4) => format!("http://{}", v4),
                SocketAddr::V6(v6) => format!("http://[{}]:{}", v6.ip(), v6.port()),
            }
        }

        fn requests(&self) -> Vec<RecordedRequest> {
            self.recorded.lock().unwrap().clone()
        }

        fn finish(mut self) -> Vec<RecordedRequest> {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            self.requests()
        }
    }

    fn read_http_request(stream: &mut TcpStream) -> RecordedRequest {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end;
        loop {
            let n = stream.read(&mut tmp).unwrap_or(0);
            if n == 0 {
                header_end = buf.len();
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }

        let header_text = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = header_text.split("\r\n");
        let request_line = lines.next().unwrap_or("");
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("").to_string();

        let mut headers = Vec::new();
        let mut content_length = 0usize;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_string();
                let val = v.trim().to_string();
                if key.eq_ignore_ascii_case("content-length") {
                    content_length = val.parse().unwrap_or(0);
                }
                headers.push((key, val));
            }
        }

        while buf.len().saturating_sub(header_end) < content_length {
            let n = stream.read(&mut tmp).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        let body_end = (header_end + content_length).min(buf.len());
        let body = String::from_utf8_lossy(&buf[header_end..body_end]).into_owned();

        RecordedRequest {
            method,
            target,
            headers,
            body,
        }
    }

    fn write_http_response(stream: &mut TcpStream, resp: &MockResponse) -> std::io::Result<()> {
        let mut raw = format!("HTTP/1.1 {} {}\r\n", resp.status, resp.reason);
        for (k, v) in &resp.headers {
            raw.push_str(&format!("{k}: {v}\r\n"));
        }
        raw.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
        raw.push_str("Connection: close\r\n\r\n");
        stream.write_all(raw.as_bytes())?;
        stream.write_all(resp.body.as_bytes())?;
        stream.flush()
    }

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn validates_base_url_and_redacts_secrets() {
        assert_send_sync::<GitLab>();
        let secret = "mock-gitlab-token-for-redaction";

        for bad in [
            "http://gitlab.example.com",
            "http://localhost:8080",
            "http://192.168.1.50:8080",
            "http://0.0.0.0:8080",
            "ftp://127.0.0.1:8080",
            "https://alice:hunter2@gitlab.example.com",
            "https://alice@gitlab.example.com",
            "https://gitlab.example.com?private_token=abc",
            "https://gitlab.example.com#section",
            "not-a-url",
        ] {
            let err = GitLab::new(bad, secret).unwrap_err();
            let msg = format!("{err:#}");
            assert!(!msg.contains(secret), "error leaked token for {bad}: {msg}");
            assert!(
                !msg.contains("hunter2"),
                "error leaked password for {bad}: {msg}"
            );
        }

        assert!(GitLab::new("https://gitlab.example.com", "").is_err());
        assert!(GitLab::new("https://gitlab.example.com", "   ").is_err());
        let bad_tok_err = GitLab::new("https://gitlab.example.com", "abc\r\nX-Inject: 1")
            .expect_err("should reject CR/LF in token");
        assert!(!format!("{bad_tok_err:#}").contains("X-Inject"));

        for good in [
            "https://gitlab.example.com",
            "https://gitlab.example.com/subpath",
            "https://gitlab.example.com/api/v4",
            "http://127.0.0.1:8080",
            "http://127.0.0.2:8080",
            "http://[::1]:8080",
        ] {
            let gl = GitLab::new(good, secret)
                .unwrap_or_else(|err| panic!("should accept {good}: {err:#}"));
            let dbg = format!("{gl:?}");
            assert!(!dbg.contains(secret), "Debug leaked token: {dbg}");
            assert!(dbg.contains("[REDACTED]"));
        }
    }

    #[test]
    fn user_with_subpath_and_private_token_header() {
        let token = "glpat-user-check-123";
        let server = MockServer::start(vec![MockResponse::json(
            200,
            r#"{"id": 7, "username": "thien", "name": "Thien"}"#,
        )]);

        let gl = GitLab::new(&format!("{}/gitlab", server.base_url()), token).unwrap();
        let user = gl.user().unwrap();
        assert_eq!(
            user,
            User {
                id: 7,
                username: "thien".into(),
            }
        );

        let reqs = server.finish();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].target, "/gitlab/api/v4/user");
        assert_eq!(reqs[0].header("private-token"), Some(token));
        assert!(!reqs[0].target.contains(token));
    }

    #[test]
    fn ipv6_numeric_loopback_supported() {
        let Ok(server) = MockServer::start_on(
            "[::1]:0",
            vec![MockResponse::json(200, r#"{"id": 1, "username": "v6"}"#)],
        ) else {
            return;
        };
        let gl = GitLab::new(&server.base_url(), "tok-v6").unwrap();
        let user = gl.user().unwrap();
        assert_eq!(user.username, "v6");
        server.finish();
    }

    #[test]
    fn todos_paginates_via_x_next_page_and_filters_to_issue_events() {
        let page1 = r#"[
            {
                "id": 101,
                "project": {"id": 42},
                "action_name": "assigned",
                "target_type": "Issue",
                "target": {"iid": 9, "title": "Crash on startup"},
                "body": "ignored when target.title exists",
                "state": "pending",
                "created_at": "2026-12-18T10:00:00Z"
            },
            {
                "id": 102,
                "project": {"id": 42},
                "action_name": "assigned",
                "target_type": "MergeRequest",
                "target": {"iid": 3, "title": "MR ignored"},
                "created_at": "2026-12-18T10:01:00Z"
            },
            {
                "id": 103,
                "project": {"id": 42},
                "action_name": "marked",
                "target_type": "Issue",
                "target": {"iid": 10, "title": "Marked ignored"},
                "created_at": "2026-12-18T10:02:00Z"
            }
        ]"#;
        let page2 = r#"[
            {
                "id": 104,
                "project": {"id": 55},
                "action_name": "mentioned",
                "target_type": "Issue",
                "target": {"iid": 12, "title": ""},
                "body": "Fallback body title",
                "created_at": "2026-12-18T10:03:00Z"
            },
            {
                "id": 105,
                "project": {"id": 55},
                "action_name": "directly_addressed",
                "target_type": "Issue",
                "target": {"iid": 14, "title": "Direct ping"},
                "created_at": "2026-12-18T10:04:00Z"
            },
            {
                "id": 106,
                "project": {"id": 55},
                "action_name": "assigned",
                "target_type": "Issue",
                "target": {"iid": 15, "title": "Done todo"},
                "state": "done",
                "created_at": "2026-12-18T10:05:00Z"
            }
        ]"#;

        let server = MockServer::start(vec![
            MockResponse::json(200, page1).with_header("x-next-page", "2"),
            MockResponse::json(200, page2).with_header("x-next-page", ""),
        ]);

        let gl = GitLab::new(&server.base_url(), "tok-todos").unwrap();
        let todos = gl.todos().unwrap();
        assert_eq!(
            todos,
            vec![
                Todo {
                    id: 101,
                    project_id: 42,
                    kind: ResourceKind::Issue,
                    iid: 9,
                    title: "Crash on startup".into(),
                    action: "assigned".into(),
                    created_at: "2026-12-18T10:00:00Z".into(),
                },
                Todo {
                    id: 104,
                    project_id: 55,
                    kind: ResourceKind::Issue,
                    iid: 12,
                    title: "Fallback body title".into(),
                    action: "mentioned".into(),
                    created_at: "2026-12-18T10:03:00Z".into(),
                },
                Todo {
                    id: 105,
                    project_id: 55,
                    kind: ResourceKind::Issue,
                    iid: 14,
                    title: "Direct ping".into(),
                    action: "directly_addressed".into(),
                    created_at: "2026-12-18T10:04:00Z".into(),
                },
            ]
        );

        let reqs = server.finish();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].target.starts_with("/api/v4/todos?"));
        assert!(reqs[1].target.contains("page=2"));
    }

    #[test]
    fn todos_follows_same_origin_link_and_blocks_cross_origin_link() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let next_link = format!("<http://{addr}/api/v4/todos?page=2&per_page=100>; rel=\"next\"");
        let handle = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = read_http_request(&mut stream);
                let resp = if idx == 0 {
                    MockResponse::json(
                        200,
                        r#"[{"id":1,"project":{"id":10},"action_name":"assigned","target_type":"Issue","target":{"iid":1,"title":"A"},"created_at":"t1"}]"#,
                    )
                    .with_header("Link", next_link.clone())
                } else {
                    MockResponse::json(
                        200,
                        r#"[{"id":2,"project":{"id":10},"action_name":"mentioned","target_type":"Issue","target":{"iid":2,"title":"B"},"created_at":"t2"}]"#,
                    )
                };
                write_http_response(&mut stream, &resp).unwrap();
            }
        });

        let gl = GitLab::new(&format!("http://{addr}"), "tok-link").unwrap();
        let todos = gl.todos().unwrap();
        assert_eq!(todos.len(), 2);
        assert_eq!(todos[0].id, 1);
        assert_eq!(todos[1].id, 2);
        handle.join().unwrap();

        // Cross-origin Link must be rejected without contacting the foreign origin.
        let foreign = MockServer::start(vec![]);
        let bad_link = format!("<{}/api/v4/todos?page=2>; rel=\"next\"", foreign.base_url());
        let origin = MockServer::start(vec![
            MockResponse::json(200, "[]").with_header("Link", bad_link),
        ]);
        let gl_bad = GitLab::new(&origin.base_url(), "tok-secret-link").unwrap();
        let err = gl_bad.todos().expect_err("must reject cross-origin Link");
        assert!(format!("{err:#}").contains("cross-origin"));
        assert!(!format!("{err:#}").contains("tok-secret-link"));
        origin.finish();
        assert!(foreign.requests().is_empty());

        // Link containing credentials must be rejected.
        let cred_server = MockServer::start(vec![]);
        let cred_addr = cred_server.addr;
        let cred_origin = MockServer::start(vec![MockResponse::json(200, "[]").with_header(
            "Link",
            format!("<http://user:pass@{cred_addr}/api/v4/todos?page=2>; rel=\"next\""),
        )]);
        let gl_cred = GitLab::new(&cred_origin.base_url(), "tok-cred").unwrap();
        let err = gl_cred
            .todos()
            .expect_err("must reject credentials in Link");
        assert!(format!("{err:#}").contains("credentials"));
        cred_origin.finish();

        // Pagination loop (Link pointing back to page 1) must be rejected.
        let loop_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let loop_addr = loop_listener.local_addr().unwrap();
        let self_link =
            format!("<http://{loop_addr}/api/v4/todos?state=pending&per_page=100>; rel=\"next\"");
        let loop_handle = thread::spawn(move || {
            let (mut stream, _) = loop_listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            let resp = MockResponse::json(200, "[]").with_header("Link", self_link);
            write_http_response(&mut stream, &resp).unwrap();
        });
        let gl_loop = GitLab::new(&format!("http://{loop_addr}"), "tok-loop").unwrap();
        let err = gl_loop.todos().expect_err("must detect pagination loop");
        assert!(format!("{err:#}").contains("pagination loop"));
        loop_handle.join().unwrap();
    }

    #[test]
    fn issue_notes_and_labels_work_with_nulls_and_pagination() {
        let server = MockServer::start(vec![
            MockResponse::json(
                200,
                r#"{
                    "iid": 7,
                    "title": "Null description issue",
                    "description": null,
                    "web_url": "https://gitlab.example/p/-/issues/7",
                    "labels": ["bug", "backend"],
                    "author": {"id": 1, "username": "alice"},
                    "assignees": [{"id": 2, "username": "bob"}]
                }"#,
            ),
            MockResponse::json(
                200,
                r#"[
                    {"body": "First comment", "author": {"id": 1, "username": "alice"}, "system": false},
                    {"body": "added ~bug label", "author": {"id": 1, "username": "alice"}, "system": true}
                ]"#,
            )
            .with_header("x-next-page", "2"),
            MockResponse::json(
                200,
                r#"[
                    {"body": "Second comment", "author": {"id": 2, "username": "bob"}}
                ]"#,
            ),
            MockResponse::json(200, r#"[{"name": "bug"}, {"name": "backend"}]"#)
                .with_header("x-next-page", "2"),
            MockResponse::json(200, r#"[{"name": "urgent"}]"#),
        ]);

        let gl = GitLab::new(&server.base_url(), "tok-read").unwrap();
        let issue = gl.issue(42, 7).unwrap();
        assert_eq!(issue.iid, 7);
        assert_eq!(issue.description, "");
        assert_eq!(issue.labels, vec!["bug", "backend"]);
        assert_eq!(issue.author.username, "alice");
        assert_eq!(issue.assignees.len(), 1);

        let notes = gl.notes(42, 7).unwrap();
        assert_eq!(
            notes,
            vec![
                Note {
                    body: "First comment".into(),
                    author: User {
                        id: 1,
                        username: "alice".into(),
                    },
                },
                Note {
                    body: "Second comment".into(),
                    author: User {
                        id: 2,
                        username: "bob".into(),
                    },
                },
            ]
        );

        let labels = gl.labels(42).unwrap();
        assert_eq!(labels, vec!["bug", "backend", "urgent"]);

        let reqs = server.finish();
        assert_eq!(reqs.len(), 5);
        assert_eq!(reqs[0].target, "/api/v4/projects/42/issues/7");
        assert!(
            reqs[1]
                .target
                .starts_with("/api/v4/projects/42/issues/7/notes?")
        );
        assert!(reqs[2].target.contains("page=2"));
        assert!(reqs[3].target.starts_with("/api/v4/projects/42/labels?"));
        assert!(reqs[4].target.contains("page=2"));
    }

    #[test]
    fn mutation_redirects_never_confirm_or_forward_a_write() {
        let server = MockServer::start(vec![
            MockResponse::json(302, "{}").with_header("Location", "/login"),
            MockResponse::json(307, "{}").with_header("Location", "/another-issue"),
            MockResponse::json(201, "{}"),
        ]);
        let git = GitLab::new(&server.base_url(), "mock-token").unwrap();
        assert!(git.add_comment(1, 2, "comment").is_err());
        assert!(git.set_labels(1, 2, &["ok".into()], &[]).is_err());
        assert!(git.add_comment(1, 2, "comment").is_err());
        let requests = server.finish();
        assert_eq!(requests.len(), 3);
        assert!(
            requests
                .iter()
                .all(|request| request.target.starts_with("/api/v4/projects/1/issues/2"))
        );
    }

    #[test]
    fn add_comment_and_set_labels_send_expected_payloads() {
        let server = MockServer::start(vec![
            MockResponse::json(201, r#"{"id": 900}"#),
            MockResponse::json(
                200,
                r#"{"iid":7,"project_id":42,"labels":["bug","priority::high"]}"#,
            ),
            MockResponse::json(200, r#"{"iid":7,"project_id":42,"labels":[]}"#),
        ]);

        let gl = GitLab::new(&server.base_url(), "tok-write").unwrap();
        gl.add_comment(42, 7, "Investigating this now.").unwrap();
        gl.set_labels(
            42,
            7,
            &["bug".into(), "priority::high".into()],
            &["triage".into()],
        )
        .unwrap();
        gl.set_labels(42, 7, &[], &["stale".into()]).unwrap();
        // Empty add + empty remove is a no-op (no HTTP request).
        gl.set_labels(42, 7, &[], &[]).unwrap();

        // Validation guards.
        assert!(gl.add_comment(42, 7, "   ").is_err());
        assert!(gl.set_labels(42, 7, &["bad,label".into()], &[]).is_err());
        assert!(gl.set_labels(42, 7, &["bad\nlabel".into()], &[]).is_err());

        let reqs = server.finish();
        assert_eq!(reqs.len(), 3);

        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].target, "/api/v4/projects/42/issues/7/notes");
        let comment_json: serde_json::Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(
            comment_json,
            serde_json::json!({"body": "Investigating this now."})
        );

        assert_eq!(reqs[1].method, "PUT");
        assert_eq!(reqs[1].target, "/api/v4/projects/42/issues/7");
        let labels_json: serde_json::Value = serde_json::from_str(&reqs[1].body).unwrap();
        assert_eq!(
            labels_json,
            serde_json::json!({"add_labels": "bug,priority::high", "remove_labels": "triage"})
        );

        assert_eq!(reqs[2].method, "PUT");
        let remove_only_json: serde_json::Value = serde_json::from_str(&reqs[2].body).unwrap();
        assert_eq!(
            remove_only_json,
            serde_json::json!({"remove_labels": "stale"})
        );
    }

    #[test]
    fn blocks_cross_origin_redirect_and_allows_same_origin_redirect() {
        let token = "glpat-no-redirect-leak";
        let foreign = MockServer::start(vec![]);
        let origin = MockServer::start(vec![
            MockResponse::json(302, "")
                .with_header("Location", format!("{}/steal", foreign.base_url())),
        ]);

        let gl = GitLab::new(&origin.base_url(), token).unwrap();
        let err = gl
            .user()
            .expect_err("cross-origin redirect must be blocked");
        let msg = format!("{err:#}");
        assert!(!msg.contains(token), "error leaked token: {msg}");
        origin.finish();
        assert!(
            foreign.requests().is_empty(),
            "foreign server must never receive redirected request"
        );

        // Same-origin redirect should succeed.
        let same_origin = MockServer::start(vec![
            MockResponse::json(302, "").with_header("Location", "/api/v4/user-v2"),
            MockResponse::json(200, r#"{"id": 9, "username": "ok"}"#),
        ]);
        let gl_same = GitLab::new(&same_origin.base_url(), token).unwrap();
        assert_eq!(gl_same.user().unwrap().username, "ok");
        let reqs = same_origin.finish();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].target, "/api/v4/user-v2");
    }

    #[test]
    fn retries_get_on_429_within_budget_and_never_retries_post() {
        // 429 with Retry-After: 0 succeeds on second attempt.
        let server = MockServer::start(vec![
            MockResponse::json(429, r#"{"message":"rate limited"}"#)
                .with_header("Retry-After", "0"),
            MockResponse::json(200, r#"{"id": 5, "username": "retried"}"#),
        ]);
        let gl = GitLab::new(&server.base_url(), "tok-429").unwrap();
        assert_eq!(gl.user().unwrap().username, "retried");
        assert_eq!(server.finish().len(), 2);

        // 429 with Retry-After exceeding budget fails fast without sleeping 60s.
        let server_exceed = MockServer::start(vec![
            MockResponse::json(429, "").with_header("Retry-After", "60"),
        ]);
        let start = Instant::now();
        let gl_exceed = GitLab::with_timeouts(
            &server_exceed.base_url(),
            "tok-429-big",
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(5),
            Duration::from_secs(2),
        )
        .unwrap();
        let err = gl_exceed
            .user()
            .expect_err("should fail fast on Retry-After: 60");
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(format!("{err:#}").contains("Retry-After: 60s"));
        assert_eq!(server_exceed.finish().len(), 1);

        // POST add_comment must NEVER auto-retry even on Retry-After: 0.
        let server_post = MockServer::start(vec![
            MockResponse::json(429, "").with_header("Retry-After", "0"),
        ]);
        let gl_post = GitLab::new(&server_post.base_url(), "tok-post-429").unwrap();
        assert!(gl_post.add_comment(1, 2, "once only").is_err());
        assert_eq!(server_post.finish().len(), 1);
    }

    #[test]
    fn enforces_bounded_timeout_and_sanitizes_errors() {
        let token = "glpat-timeout-secret";
        let slow_server = MockServer::start(vec![
            MockResponse::json(200, r#"{"id": 1, "username": "slow"}"#)
                .with_delay(Duration::from_millis(600)),
        ]);

        let gl_slow = GitLab::with_timeouts(
            &slow_server.base_url(),
            token,
            Duration::from_secs(1),
            Duration::from_millis(120),
            Duration::from_millis(250),
            Duration::from_secs(1),
        )
        .unwrap();

        let started = Instant::now();
        let timeout_err = gl_slow
            .add_comment(1, 2, "may be unknown")
            .expect_err("must time out");
        assert!(started.elapsed() < Duration::from_millis(500));
        let msg = format!("{timeout_err:#}");
        assert!(msg.contains("timed out"), "unexpected error: {msg}");
        assert!(!msg.contains(token), "error leaked token: {msg}");
        assert!(
            timeout_err.chain().any(|e| e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|r| r.is_timeout())),
            "timeout cause should remain inspectable for unknown-delivery handling"
        );
        slow_server.finish();

        let auth_server = MockServer::start(vec![MockResponse::json(
            401,
            r#"{"message":"401 Unauthorized"}"#,
        )]);
        let gl_auth = GitLab::new(&auth_server.base_url(), token).unwrap();
        let auth_err = gl_auth.user().expect_err("401 must fail");
        let auth_msg = format!("{auth_err:#}");
        assert!(
            auth_msg.contains("401"),
            "unexpected auth error: {auth_msg}"
        );
        assert!(!auth_msg.contains(token));
        auth_server.finish();
    }

    #[test]
    fn models_serde_roundtrip() {
        let user = User {
            id: 1,
            username: "alice".into(),
        };
        let todo = Todo {
            id: 10,
            project_id: 42,
            kind: ResourceKind::Issue,
            iid: 7,
            title: "Fix bug".into(),
            action: "assigned".into(),
            created_at: "2026-12-18T10:00:00Z".into(),
        };
        let issue = Issue {
            project_id: Some(42),
            moved_to_id: None,
            iid: 7,
            title: "Fix bug".into(),
            description: "Details".into(),
            web_url: "https://gitlab.example/p/-/issues/7".into(),
            labels: vec!["bug".into()],
            author: user.clone(),
            assignees: vec![user.clone()],
        };
        let note = Note {
            body: "Looks good".into(),
            author: user.clone(),
        };

        assert_eq!(
            serde_json::from_str::<User>(&serde_json::to_string(&user).unwrap()).unwrap(),
            user
        );
        assert_eq!(
            serde_json::from_str::<Todo>(&serde_json::to_string(&todo).unwrap()).unwrap(),
            todo
        );
        assert_eq!(
            serde_json::from_str::<Issue>(&serde_json::to_string(&issue).unwrap()).unwrap(),
            issue
        );
        assert_eq!(
            serde_json::from_str::<Note>(&serde_json::to_string(&note).unwrap()).unwrap(),
            note
        );
    }

    #[test]
    fn resource_kind_helpers_traits_and_legacy_todo_deserialization() {
        fn assert_kind_traits<
            T: Clone
                + Copy
                + fmt::Debug
                + fmt::Display
                + Default
                + PartialEq
                + Eq
                + std::hash::Hash
                + Serialize
                + for<'de> Deserialize<'de>,
        >() {
        }
        assert_kind_traits::<ResourceKind>();

        assert_eq!(ResourceKind::default(), ResourceKind::Issue);
        assert_eq!(ResourceKind::Issue.api_segment(), "issues");
        assert_eq!(ResourceKind::MergeRequest.api_segment(), "merge_requests");
        assert_eq!(ResourceKind::Issue.display(), "Issue");
        assert_eq!(ResourceKind::MergeRequest.display(), "Merge request");
        assert_eq!(format!("{}", ResourceKind::Issue), "Issue");
        assert_eq!(format!("{}", ResourceKind::MergeRequest), "Merge request");

        let mut kinds = HashSet::new();
        kinds.insert(ResourceKind::Issue);
        kinds.insert(ResourceKind::MergeRequest);
        assert_eq!(kinds.len(), 2);

        // Old persisted Todo JSON without `kind` must deserialize as `ResourceKind::Issue`.
        let legacy_json = r#"{
            "id": 10,
            "project_id": 42,
            "iid": 7,
            "title": "Legacy issue event",
            "action": "assigned",
            "created_at": "2026-12-18T10:00:00Z"
        }"#;
        let legacy_todo: Todo = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy_todo.kind, ResourceKind::Issue);
        assert_eq!(legacy_todo.id, 10);
        assert_eq!(legacy_todo.project_id, 42);
        assert_eq!(legacy_todo.iid, 7);

        let mr_todo = Todo {
            id: 11,
            project_id: 99,
            kind: ResourceKind::MergeRequest,
            iid: 19,
            title: "Refactor auth".into(),
            action: "mentioned".into(),
            created_at: "2026-12-18T11:00:00Z".into(),
        };
        let encoded = serde_json::to_string(&mr_todo).unwrap();
        assert_eq!(serde_json::from_str::<Todo>(&encoded).unwrap(), mr_todo);
    }

    #[test]
    fn canonical_instance_unifies_aliases_without_collapsing_real_subpaths() {
        assert_eq!(
            canonical_instance(" HTTPS://GitLab.Example:443/api/v4/ ").unwrap(),
            "https://gitlab.example"
        );
        assert_eq!(
            canonical_instance("https://gitlab.example/gitlab/api/v4/").unwrap(),
            "https://gitlab.example/gitlab"
        );
        assert_eq!(
            canonical_instance("https://gitlab.example:444/gitlab/").unwrap(),
            "https://gitlab.example:444/gitlab"
        );
        assert_eq!(
            canonical_instance("https://gitlab.example/api/v4/api/v4/").unwrap(),
            "https://gitlab.example/api/v4/api/v4"
        );
    }

    #[test]
    fn todos_includes_mr_mentions_and_filters_non_mention_mr_actions() {
        let payload = r#"[
            {
                "id": 201,
                "project": {"id": 42},
                "action_name": "assigned",
                "target_type": "Issue",
                "target": {"iid": 9, "title": "Issue assigned"},
                "state": "pending",
                "created_at": "2026-12-18T10:00:00Z"
            },
            {
                "id": 202,
                "project": {"id": 77},
                "action_name": "mentioned",
                "target_type": "MergeRequest",
                "target": {"iid": 19, "title": "MR mentioned"},
                "state": "pending",
                "created_at": "2026-12-18T10:01:00Z"
            },
            {
                "id": 203,
                "action_name": "directly_addressed",
                "target_type": "MergeRequest",
                "target": {"iid": 20, "project_id": 88, "title": ""},
                "body": "Direct MR ping",
                "created_at": "2026-12-18T10:02:00Z"
            },
            {
                "id": 204,
                "project": {"id": 77},
                "action_name": "assigned",
                "target_type": "MergeRequest",
                "target": {"iid": 21, "title": "MR assigned ignored"},
                "created_at": "2026-12-18T10:03:00Z"
            },
            {
                "id": 205,
                "project": {"id": 77},
                "action_name": "review_requested",
                "target_type": "MergeRequest",
                "target": {"iid": 22, "title": "MR review ignored"},
                "created_at": "2026-12-18T10:04:00Z"
            },
            {
                "id": 206,
                "project": {"id": 77},
                "action_name": "approval_required",
                "target_type": "MergeRequest",
                "target": {"iid": 23, "title": "MR approval ignored"},
                "created_at": "2026-12-18T10:05:00Z"
            },
            {
                "id": 207,
                "project": {"id": 77},
                "action_name": "mentioned",
                "target_type": "MergeRequest",
                "target": {"iid": 24, "title": "Done MR mention"},
                "state": "done",
                "created_at": "2026-12-18T10:06:00Z"
            },
            {
                "id": 208,
                "project": {"id": "opaque"},
                "action_name": "mentioned",
                "target_type": "Commit",
                "target": {"iid": "sha", "title": "Commit mention ignored"},
                "created_at": "2026-12-18T10:07:00Z"
            }
        ]"#;

        let server = MockServer::start(vec![MockResponse::json(200, payload)]);
        let gl = GitLab::new(&server.base_url(), "tok-mr-todos").unwrap();
        let todos = gl.todos().unwrap();
        assert_eq!(
            todos,
            vec![
                Todo {
                    id: 201,
                    project_id: 42,
                    kind: ResourceKind::Issue,
                    iid: 9,
                    title: "Issue assigned".into(),
                    action: "assigned".into(),
                    created_at: "2026-12-18T10:00:00Z".into(),
                },
                Todo {
                    id: 202,
                    project_id: 77,
                    kind: ResourceKind::MergeRequest,
                    iid: 19,
                    title: "MR mentioned".into(),
                    action: "mentioned".into(),
                    created_at: "2026-12-18T10:01:00Z".into(),
                },
                Todo {
                    id: 203,
                    project_id: 88,
                    kind: ResourceKind::MergeRequest,
                    iid: 20,
                    title: "Direct MR ping".into(),
                    action: "directly_addressed".into(),
                    created_at: "2026-12-18T10:02:00Z".into(),
                },
            ]
        );
        server.finish();
    }

    #[test]
    fn target_and_target_notes_support_merge_requests() {
        let server = MockServer::start(vec![
            MockResponse::json(
                200,
                r#"{
                    "iid": 19,
                    "project_id": 77,
                    "title": "Improve MR handling",
                    "description": null,
                    "web_url": "https://gitlab.example/group/repo/-/merge_requests/19",
                    "labels": ["backend", "review"],
                    "author": {"id": 1, "username": "alice"},
                    "assignees": [{"id": 2, "username": "bob"}],
                    "source_branch": "feat/mr",
                    "target_branch": "main"
                }"#,
            ),
            MockResponse::json(
                200,
                r#"[
                    {"body": "Please check edge case", "author": {"id": 1, "username": "alice"}, "system": false},
                    {"body": "marked as ready", "author": {"id": 1, "username": "alice"}, "system": true}
                ]"#,
            )
            .with_header("x-next-page", "2"),
            MockResponse::json(
                200,
                r#"[
                    {"body": "Fixed in latest commit", "author": {"id": 2, "username": "bob"}}
                ]"#,
            ),
        ]);

        let gl = GitLab::new(&server.base_url(), "tok-mr-read").unwrap();
        let mr = gl.target(ResourceKind::MergeRequest, 77, 19).unwrap();
        assert_eq!(mr.iid, 19);
        assert_eq!(mr.project_id, Some(77));
        assert_eq!(mr.moved_to_id, None);
        assert_eq!(mr.title, "Improve MR handling");
        assert_eq!(mr.description, "");
        assert_eq!(
            mr.web_url,
            "https://gitlab.example/group/repo/-/merge_requests/19"
        );
        assert_eq!(mr.labels, vec!["backend", "review"]);
        assert_eq!(mr.author.username, "alice");
        assert_eq!(mr.assignees.len(), 1);

        let notes = gl.target_notes(ResourceKind::MergeRequest, 77, 19).unwrap();
        assert_eq!(
            notes,
            vec![
                Note {
                    body: "Please check edge case".into(),
                    author: User {
                        id: 1,
                        username: "alice".into(),
                    },
                },
                Note {
                    body: "Fixed in latest commit".into(),
                    author: User {
                        id: 2,
                        username: "bob".into(),
                    },
                },
            ]
        );

        let reqs = server.finish();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].target, "/api/v4/projects/77/merge_requests/19");
        assert!(
            reqs[1]
                .target
                .starts_with("/api/v4/projects/77/merge_requests/19/notes?")
        );
        assert!(reqs[2].target.contains("page=2"));
    }

    #[test]
    fn target_mutations_support_merge_requests_and_preserve_write_safety() {
        let server = MockServer::start(vec![
            // 0: valid MR comment
            MockResponse::json(201, r#"{"id": 901}"#),
            // 1: valid MR label update
            MockResponse::json(200, r#"{"iid": 19, "project_id": 77, "labels": ["ready"]}"#),
            // 2: MR comment redirect must not be followed
            MockResponse::json(302, "{}").with_header("Location", "/login"),
            // 3: MR label redirect must not be followed
            MockResponse::json(307, "{}").with_header("Location", "/other-mr"),
            // 4: MR comment 429 must never auto-retry and returns CommentRejected
            MockResponse::json(429, "").with_header("Retry-After", "0"),
            // 5: MR label 429 must never auto-retry
            MockResponse::json(429, "").with_header("Retry-After", "0"),
            // 6: MR label identity mismatch (wrong iid)
            MockResponse::json(
                200,
                r#"{"iid": 999, "project_id": 77, "labels": ["ready"]}"#,
            ),
            // 7: MR label confirmation failure (missing added label)
            MockResponse::json(200, r#"{"iid": 19, "project_id": 77, "labels": []}"#),
        ]);

        let gl = GitLab::new(&server.base_url(), "tok-mr-write").unwrap();
        gl.add_target_comment(ResourceKind::MergeRequest, 77, 19, "Looks good!")
            .unwrap();
        let updated = gl
            .set_target_labels(
                ResourceKind::MergeRequest,
                77,
                19,
                &["ready".into()],
                &["wip".into()],
            )
            .unwrap();
        assert_eq!(updated, Some(vec!["ready".into()]));

        // Empty add + remove is a no-op (no HTTP request).
        assert_eq!(
            gl.set_target_labels(ResourceKind::MergeRequest, 77, 19, &[], &[])
                .unwrap(),
            None
        );

        // Redirects blocked on MR mutations.
        assert!(
            gl.add_target_comment(ResourceKind::MergeRequest, 77, 19, "no redirect")
                .is_err()
        );
        assert!(
            gl.set_target_labels(ResourceKind::MergeRequest, 77, 19, &["ready".into()], &[])
                .is_err()
        );

        // 429 never retried; comment rejection preserves CommentRejected.
        let rejected = gl
            .add_target_comment(ResourceKind::MergeRequest, 77, 19, "once only")
            .expect_err("429 must fail without retry");
        assert!(rejected.downcast_ref::<CommentRejected>().is_some());
        assert!(
            gl.set_target_labels(ResourceKind::MergeRequest, 77, 19, &["ready".into()], &[])
                .is_err()
        );

        // Response identity check and label confirmation check on MR.
        let mismatch = gl
            .set_target_labels(ResourceKind::MergeRequest, 77, 19, &["ready".into()], &[])
            .expect_err("wrong iid must fail");
        assert!(format!("{mismatch:#}").contains("merge request"));

        let unconfirmed = gl
            .set_target_labels(ResourceKind::MergeRequest, 77, 19, &["ready".into()], &[])
            .expect_err("missing added label must fail");
        assert!(format!("{unconfirmed:#}").contains("approved label changes"));

        let reqs = server.finish();
        assert_eq!(reqs.len(), 8);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(
            reqs[0].target,
            "/api/v4/projects/77/merge_requests/19/notes"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[0].body).unwrap(),
            serde_json::json!({"body": "Looks good!"})
        );
        assert_eq!(reqs[1].method, "PUT");
        assert_eq!(reqs[1].target, "/api/v4/projects/77/merge_requests/19");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[1].body).unwrap(),
            serde_json::json!({"add_labels": "ready", "remove_labels": "wip"})
        );
        assert!(reqs.iter().all(|req| {
            req.target
                .starts_with("/api/v4/projects/77/merge_requests/19")
        }));
    }

    #[test]
    fn update_target_metadata_routes_issue_and_mr_and_rejects_unconfirmed_assignees() {
        let server = MockServer::start(vec![
            MockResponse::json(
                200,
                r#"{
                    "iid": 4,
                    "project_id": 12,
                    "title": "Issue title",
                    "description": "",
                    "web_url": "https://gitlab.example/p/-/issues/4",
                    "labels": ["keep", "triaged"],
                    "author": {"id": 1, "username": "alice"},
                    "assignees": [{"id": 2, "username": "bob"}, {"id": 9, "username": "carol"}]
                }"#,
            ),
            MockResponse::json(
                200,
                r#"{
                    "iid": 19,
                    "project_id": 77,
                    "title": "MR title",
                    "description": "",
                    "web_url": "https://gitlab.example/p/-/merge_requests/19",
                    "labels": ["ready"],
                    "author": {"id": 1, "username": "alice"},
                    "assignees": [{"id": 9, "username": "carol"}]
                }"#,
            ),
            // GitLab CE style single-assignee replacement omits existing assignee 2:
            MockResponse::json(
                200,
                r#"{
                    "iid": 4,
                    "project_id": 12,
                    "title": "Issue title",
                    "description": "",
                    "web_url": "https://gitlab.example/p/-/issues/4",
                    "labels": ["keep"],
                    "author": {"id": 1, "username": "alice"},
                    "assignees": [{"id": 9, "username": "carol"}]
                }"#,
            ),
            // 403 permission error must fail without retries:
            MockResponse::json(403, r#"{"message": "403 Forbidden"}"#),
        ]);

        let gl = GitLab::new(&server.base_url(), "tok-meta").unwrap();
        assert!(
            gl.update_target_metadata(ResourceKind::Issue, 12, 4, &[], &[], None)
                .is_err()
        );
        assert!(
            gl.update_target_metadata(ResourceKind::Issue, 12, 4, &[], &[], Some(vec![]))
                .is_err()
        );

        let updated_issue = gl
            .update_target_metadata(
                ResourceKind::Issue,
                12,
                4,
                &["triaged".into()],
                &["wip".into()],
                Some(vec![2, 9]),
            )
            .unwrap();
        assert_eq!(updated_issue.labels, vec!["keep", "triaged"]);
        assert_eq!(updated_issue.assignees.len(), 2);

        let updated_mr = gl
            .update_target_metadata(
                ResourceKind::MergeRequest,
                77,
                19,
                &["ready".into()],
                &[],
                None,
            )
            .unwrap();
        assert_eq!(updated_mr.labels, vec!["ready"]);

        let dropped_assignee = gl
            .update_target_metadata(ResourceKind::Issue, 12, 4, &[], &[], Some(vec![2, 9]))
            .expect_err("dropping an existing assignee must fail");
        assert!(format!("{dropped_assignee:#}").contains("did not confirm"));

        assert!(
            gl.update_target_metadata(ResourceKind::Issue, 12, 4, &["triaged".into()], &[], None,)
                .is_err()
        );

        let reqs = server.finish();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].method, "PUT");
        assert_eq!(reqs[0].target, "/api/v4/projects/12/issues/4");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[0].body).unwrap(),
            serde_json::json!({
                "add_labels": "triaged",
                "remove_labels": "wip",
                "assignee_ids": [2, 9]
            })
        );
        assert_eq!(reqs[1].method, "PUT");
        assert_eq!(reqs[1].target, "/api/v4/projects/77/merge_requests/19");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reqs[1].body).unwrap(),
            serde_json::json!({"add_labels": "ready"})
        );
    }
}
