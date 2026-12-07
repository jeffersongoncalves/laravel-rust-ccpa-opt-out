//! CCPA/CPRA opt-outs for Laravel for Rust: an append-only ledger of the consumer's "Do Not Sell
//! or Share" (Cal. Civ. Code §1798.120) and "Limit the Use of My Sensitive Personal Information"
//! (§1798.121) choices, for users and anonymous visitors; Global Privacy Control as a valid opt-out
//! (CCPA Regulations §7025) through [`HonorGlobalPrivacyControl`]; the 12-month wait before asking
//! to opt back in (§1798.135(c)(4)); an optional `POST ccpa/opt-out` endpoint and claiming a
//! visitor's choices on login.

use std::marker::PhantomData;

use laravel::auth::Authenticatable;
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::cookie::Cookie;
use laravel::foundation::ServiceProvider;
use laravel::http::{IntoResponse, Json, Middleware, Next, Request, Response};
use laravel::model::{Changes, Hooks, create, model};
use laravel::time::{Span, Timestamp, ToSpan, tz::TimeZone};
use serde_json::{Value, json};

pub use laravel_rust_privacy::{ConsentSubject, Details, Subject};

/// The cookie holding a visitor's anonymous id.
pub const COOKIE: &str = "ccpa_opt_out_id";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptOutRight {
    /// Opt out of the sale or sharing of personal information (§1798.120).
    SaleSharing,
    /// Limit the use and disclosure of sensitive personal information (§1798.121).
    LimitSensitive,
}

impl OptOutRight {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SaleSharing => "sale_sharing",
            Self::LimitSensitive => "limit_sensitive",
        }
    }
}

pub const OPTED_OUT: &str = "opted_out";
pub const OPTED_IN: &str = "opted_in";

/// Package config.
#[derive(Debug, Clone)]
pub struct OptOutConfig {
    /// `CCPA_OPT_OUT_STORE_REQUEST`, default true: keep the IP address and user agent of the
    /// endpoint and GPC records (requests are kept 24 months, CCPA Regulations §7101).
    pub store_request: bool,
    /// `CCPA_OPT_OUT_HONOR_GPC`, default true: `Sec-GPC: 1` opts out of sale and sharing.
    pub honor_gpc: bool,
    /// `CCPA_OPT_OUT_REASK_AFTER`, default `12 months`: wait this long after an opt-out before
    /// asking to opt back in. The consumer can still opt in on their own.
    pub reask_after: Span,
    /// `CCPA_OPT_OUT_ROUTE`: path of the `POST` endpoint; unset = no endpoint.
    pub route: Option<String>,
}

impl Default for OptOutConfig {
    fn default() -> Self {
        Self {
            store_request: true,
            honor_gpc: true,
            reask_after: 12.months(),
            route: None,
        }
    }
}

fn config() -> OptOutConfig {
    laravel::config::config().section::<OptOutConfig>().clone()
}

/// One immutable opt-out or opt-in. A new choice is a new row; only `ip_address` and
/// `user_agent` may change, so a consumer can still be deidentified.
#[model(hooks, table = "ccpa_opt_outs")]
pub struct OptOutRecord {
    pub id: i64,
    pub subject_type: Option<String>,
    pub subject_id: Option<String>,
    pub anonymous_id: Option<String>,
    /// [`OptOutRight::as_str`].
    pub right: String,
    /// [`OPTED_OUT`] or [`OPTED_IN`].
    pub action: String,
    /// `form`, `gpc`, `claimed`...
    pub source: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub metadata: Option<Value>,
    pub created_at: Timestamp,
}

impl Hooks for OptOutRecord {
    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        if changes
            .iter()
            .any(|change| !["ip_address", "user_agent"].contains(&change.column))
        {
            return Err(laravel::Error::msg(
                "Opt-out records are append-only: record a new choice instead.",
            ));
        }
        Ok(())
    }

    async fn deleting(&self) -> laravel::Result<()> {
        Err(laravel::Error::msg(
            "Opt-out records are append-only and cannot be deleted. Deidentify them instead.",
        ))
    }
}

impl OptOutRecord {
    #[must_use]
    pub fn is_opt_out(&self) -> bool {
        self.action == OPTED_OUT
    }
}

async fn write(
    subject: &ConsentSubject,
    right: OptOutRight,
    action: &str,
    details: Details,
) -> laravel::Result<OptOutRecord> {
    let (subject_type, subject_id, anonymous_id) = match subject {
        ConsentSubject::User(user) => (Some(user.kind.clone()), Some(user.id.clone()), None),
        ConsentSubject::Anonymous(id) => (None, None, Some(id.clone())),
    };
    create!(OptOutRecord {
        subject_type,
        subject_id,
        anonymous_id,
        right: right.as_str(),
        action,
        source: details.source,
        ip_address: details.ip_address,
        user_agent: details.user_agent,
        metadata: details.metadata,
        created_at: Timestamp::now(),
    })
    .await
}

/// # Errors
///
/// When the insert fails.
pub async fn opt_out(
    subject: &ConsentSubject,
    right: OptOutRight,
    details: Details,
) -> laravel::Result<OptOutRecord> {
    write(subject, right, OPTED_OUT, details).await
}

/// The consumer opts back in. Only ask for it once [`can_ask_to_opt_in`] says so.
///
/// # Errors
///
/// When the insert fails.
pub async fn opt_in(
    subject: &ConsentSubject,
    right: OptOutRight,
    details: Details,
) -> laravel::Result<OptOutRecord> {
    write(subject, right, OPTED_IN, details).await
}

fn query(subject: &ConsentSubject) -> laravel::db::Builder<OptOutRecord> {
    match subject {
        ConsentSubject::User(user) => OptOutRecord::query().filter(
            OptOutRecord::subject_type.eq(user.kind.clone())
                & OptOutRecord::subject_id.eq(user.id.clone()),
        ),
        ConsentSubject::Anonymous(id) => {
            OptOutRecord::query().filter(OptOutRecord::anonymous_id.eq(id.clone()))
        }
    }
}

/// # Errors
///
/// When the query fails.
pub async fn latest(
    subject: &ConsentSubject,
    right: OptOutRight,
) -> laravel::Result<Option<OptOutRecord>> {
    query(subject)
        .filter(OptOutRecord::right.eq(right.as_str()))
        .order_by(OptOutRecord::id.desc())
        .first()
        .await
}

/// Every choice, oldest first, optionally for one right.
///
/// # Errors
///
/// When the query fails.
pub async fn history(
    subject: &ConsentSubject,
    right: Option<OptOutRight>,
) -> laravel::Result<Vec<OptOutRecord>> {
    let mut records = query(subject);
    if let Some(right) = right {
        records = records.filter(OptOutRecord::right.eq(right.as_str()));
    }
    records.order_by(OptOutRecord::id.asc()).get().await
}

/// # Errors
///
/// When the query fails.
pub async fn has_opted_out(
    subject: Option<&ConsentSubject>,
    right: OptOutRight,
) -> laravel::Result<bool> {
    match subject {
        Some(subject) => Ok(latest(subject, right)
            .await?
            .is_some_and(|record| record.is_opt_out())),
        None => Ok(false),
    }
}

/// Whether you may sell or share this consumer's personal information.
///
/// # Errors
///
/// When the query fails.
pub async fn allows_sale_or_sharing(subject: Option<&ConsentSubject>) -> laravel::Result<bool> {
    Ok(!has_opted_out(subject, OptOutRight::SaleSharing).await?)
}

/// Whether you may use sensitive personal information beyond the purposes of §1798.121(a).
///
/// # Errors
///
/// When the query fails.
pub async fn allows_sensitive_use(subject: Option<&ConsentSubject>) -> laravel::Result<bool> {
    Ok(!has_opted_out(subject, OptOutRight::LimitSensitive).await?)
}

/// Never asked, opted in, or the opt-out is older than `reask_after`.
///
/// # Errors
///
/// When the query fails.
pub async fn can_ask_to_opt_in(
    subject: &ConsentSubject,
    right: OptOutRight,
) -> laravel::Result<bool> {
    let Some(latest) = latest(subject, right).await? else {
        return Ok(true);
    };
    if !latest.is_opt_out() {
        return Ok(true);
    }
    let after = latest
        .created_at
        .to_zoned_datetime(TimeZone::UTC)
        .checked_add(config().reask_after)?
        .timestamp();
    Ok(after <= Timestamp::now())
}

/// Carry a visitor's choices over to the account they log into. For each right, the visitor's
/// latest choice is copied (source `claimed`) unless the user already decided after it.
///
/// # Errors
///
/// When a query fails.
pub async fn claim(anonymous_id: &str, user: &Subject) -> laravel::Result<Vec<OptOutRecord>> {
    let visitor = ConsentSubject::Anonymous(anonymous_id.to_owned());
    let owner = ConsentSubject::User(user.clone());
    let mut seen = Vec::new();
    let mut claimed = Vec::new();
    for record in query(&visitor)
        .order_by(OptOutRecord::id.desc())
        .get()
        .await?
    {
        if seen.contains(&record.right) {
            continue;
        }
        seen.push(record.right.clone());
        let own = query(&owner)
            .filter(OptOutRecord::right.eq(record.right.clone()))
            .order_by(OptOutRecord::id.desc())
            .first()
            .await?;
        if let Some(own) = own {
            // A claimed record counts as of the choice it copied.
            let order = if own.source.as_deref() == Some("claimed") {
                own.metadata
                    .as_ref()
                    .and_then(|m| m.get("claimed_record_id"))
                    .and_then(Value::as_i64)
                    .unwrap_or(own.id)
            } else {
                own.id
            };
            if order >= record.id {
                continue;
            }
        }
        claimed.push(
            create!(OptOutRecord {
                subject_type: Some(user.kind.clone()),
                subject_id: Some(user.id.clone()),
                anonymous_id: None::<String>,
                right: record.right.clone(),
                action: record.action.clone(),
                source: Some("claimed".to_owned()),
                ip_address: record.ip_address.clone(),
                user_agent: record.user_agent.clone(),
                metadata: Some(
                    json!({ "anonymous_id": anonymous_id, "claimed_record_id": record.id })
                ),
                created_at: Timestamp::now(),
            })
            .await?,
        );
    }
    Ok(claimed)
}

/// After a login: carry the visitor's choices (from the [`COOKIE`]) over to `user`.
///
/// # Errors
///
/// When a query fails.
pub async fn claim_visitor(
    request: &Request,
    user: &Subject,
) -> laravel::Result<Vec<OptOutRecord>> {
    match request.cookie(COOKIE).filter(|id| !id.is_empty()) {
        Some(id) => claim(&id, user).await,
        None => Ok(Vec::new()),
    }
}

/// Who is asking: the logged-in user, or the visitor of the [`COOKIE`]; a new visitor gets a new
/// id, returned second so the caller sets the cookie.
async fn visitor<U: Authenticatable>(
    request: &Request,
) -> laravel::Result<(ConsentSubject, Option<String>)> {
    if let Some(user) = request.user::<U>().await? {
        return Ok((ConsentSubject::User(Subject::of(&user)), None));
    }
    if let Some(id) = request.cookie(COOKIE).filter(|id| !id.is_empty()) {
        return Ok((ConsentSubject::Anonymous(id), None));
    }
    let id = laravel::str::uuid().to_string();
    Ok((ConsentSubject::Anonymous(id.clone()), Some(id)))
}

fn with_visitor_cookie(response: Response, new_id: Option<String>) -> Response {
    match new_id {
        Some(id) => response.with_cookie(Cookie::new(COOKIE, id).max_age(400.days()).path("/")),
        None => response,
    }
}

fn request_details(request: &Request, source: &str) -> Details {
    let details = if config().store_request {
        Details::from_request(request)
    } else {
        Details::default()
    };
    details.source(source)
}

fn sends_gpc(request: &Request) -> bool {
    request.header("sec-gpc").map(str::trim) == Some("1")
}

/// For ad pixels and data broker tags: false when the request carries a GPC signal or the user
/// (or the cookie's visitor) opted out of sale and sharing.
///
/// # Errors
///
/// When a query fails.
pub async fn sale_allowed<U: Authenticatable>(request: &Request) -> laravel::Result<bool> {
    if sends_gpc(request) {
        return Ok(false);
    }
    let subject = match request.user::<U>().await? {
        Some(user) => Some(ConsentSubject::User(Subject::of(&user))),
        None => request
            .cookie(COOKIE)
            .filter(|id| !id.is_empty())
            .map(ConsentSubject::Anonymous),
    };
    allows_sale_or_sharing(subject.as_ref()).await
}

/// Records a Global Privacy Control signal (`Sec-GPC: 1`) once, as an opt-out of sale and sharing
/// (source `gpc`) for the user or the visitor sending it.
pub struct HonorGlobalPrivacyControl<U>(PhantomData<fn() -> U>);

impl<U> HonorGlobalPrivacyControl<U> {
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<U> Default for HonorGlobalPrivacyControl<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U> Clone for HonorGlobalPrivacyControl<U> {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl<U: Authenticatable> Middleware for HonorGlobalPrivacyControl<U> {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if !(config().honor_gpc && sends_gpc(&request)) {
            return Ok(next.run(request).await);
        }
        let (subject, new_id) = visitor::<U>(&request).await?;
        if !has_opted_out(Some(&subject), OptOutRight::SaleSharing).await? {
            opt_out(
                &subject,
                OptOutRight::SaleSharing,
                request_details(&request, "gpc"),
            )
            .await?;
        }
        Ok(with_visitor_cookie(next.run(request).await, new_id))
    }
}

/// What the "Do Not Sell or Share" / "Limit the Use" links post.
#[derive(Debug, serde::Deserialize)]
pub struct Choice {
    pub right: OptOutRight,
    pub opted_out: bool,
}

/// `POST` `{"right": "sale_sharing" | "limit_sensitive", "opted_out": bool}`: records the user's
/// or visitor's choice (source `form`), answers `201 {"right", "action"}`.
///
/// # Errors
///
/// `422` for a bad body; query errors.
pub async fn record_choice<U: Authenticatable>(request: Request) -> laravel::Result<Response> {
    let (subject, new_id) = visitor::<U>(&request).await?;
    let details = request_details(&request, "form");
    let body = laravel::axum::body::to_bytes(request.into_http().into_body(), 16 * 1024)
        .await
        .map_err(|_| laravel::abort(413))?;
    let choice: Choice = serde_json::from_slice(&body).map_err(|_| {
        laravel::abort_with(
            422,
            "Send {\"right\": \"sale_sharing\" | \"limit_sensitive\", \"opted_out\": bool}.",
        )
    })?;
    let record = if choice.opted_out {
        opt_out(&subject, choice.right, details).await?
    } else {
        opt_in(&subject, choice.right, details).await?
    };
    let response = (
        laravel::http::StatusCode::CREATED,
        Json(json!({ "right": record.right, "action": record.action })),
    )
        .into_response();
    Ok(with_visitor_cookie(response, new_id))
}

/// Registers the migration and, when `CCPA_OPT_OUT_ROUTE` is set, the `POST` endpoint in the
/// `web` group. Add [`HonorGlobalPrivacyControl`] to your routes yourself.
pub struct CcpaOptOutServiceProvider<U>(PhantomData<fn() -> U>);

impl<U> CcpaOptOutServiceProvider<U> {
    #[must_use]
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<U> Default for CcpaOptOutServiceProvider<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U: Authenticatable> ServiceProvider for CcpaOptOutServiceProvider<U> {
    fn config(&self, config: &mut Config, env: &Env) {
        let defaults = OptOutConfig::default();
        config.set(OptOutConfig {
            store_request: env
                .get("CCPA_OPT_OUT_STORE_REQUEST")
                .unwrap_or(defaults.store_request),
            honor_gpc: env
                .get("CCPA_OPT_OUT_HONOR_GPC")
                .unwrap_or(defaults.honor_gpc),
            reask_after: env
                .get::<String>("CCPA_OPT_OUT_REASK_AFTER")
                .and_then(|text| text.parse::<Span>().ok())
                .unwrap_or(defaults.reask_after),
            route: env
                .get::<String>("CCPA_OPT_OUT_ROUTE")
                .filter(|path| !path.is_empty()),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(migrations());
        if let Some(path) = app.config().section::<OptOutConfig>().route.clone() {
            let path = format!("/{}", path.trim_matches('/'));
            app.routing().web(move |route| {
                route.post(&path, record_choice::<U>);
            });
        }
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");
