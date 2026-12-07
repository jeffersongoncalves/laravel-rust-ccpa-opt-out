use laravel::auth::{Authenticatable, RememberToken};
use laravel::config::Env;
use laravel::model::{self, model};
use laravel::testing::prelude::*;
use laravel_rust_ccpa_opt_out::{
    COOKIE, CcpaOptOutServiceProvider, ConsentSubject, Details, HonorGlobalPrivacyControl,
    OptOutRecord, OptOutRight, allows_sale_or_sharing, allows_sensitive_use, can_ask_to_opt_in,
    claim, has_opted_out, history, opt_in, opt_out,
};
use laravel_rust_privacy::Subject;
use serde_json::{Value, json};

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: Option<laravel::hash::PasswordHash>,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            ),
            ("APP_URL", "http://localhost"),
            ("SESSION_DRIVER", "memory"),
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CCPA_OPT_OUT_ROUTE", "ccpa/opt-out"),
        ]))
        .with_providers(|providers| {
            providers.add(CcpaOptOutServiceProvider::<User>::new());
        })
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_routing(|route, _| {
            route.web(|route| {
                route
                    .get("/", || async { "ok" })
                    .middleware(HonorGlobalPrivacyControl::<User>::new());
            });
        })
        .refresh_database()
        .create()
}

#[tokio::test]
async fn ledger_reask_rule_and_claim() {
    app()
        .scope(async || {
            let browser = ConsentSubject::Anonymous("abc".into());
            let ann = Subject::new("User", 1);
            let user = ConsentSubject::User(ann.clone());

            assert!(allows_sale_or_sharing(None).await?);
            assert!(can_ask_to_opt_in(&browser, OptOutRight::SaleSharing).await?);

            opt_in(&user, OptOutRight::SaleSharing, Details::default()).await?;
            opt_out(&browser, OptOutRight::SaleSharing, Details::default()).await?;
            opt_out(&browser, OptOutRight::LimitSensitive, Details::default()).await?;
            assert!(!allows_sale_or_sharing(Some(&browser)).await?);
            assert!(!allows_sensitive_use(Some(&browser)).await?);
            assert!(
                !can_ask_to_opt_in(&browser, OptOutRight::SaleSharing).await?,
                "12 months must pass"
            );

            opt_out(&browser, OptOutRight::LimitSensitive, Details::default()).await?;
            opt_in(&user, OptOutRight::LimitSensitive, Details::default()).await?;
            let claimed = claim("abc", &ann).await?;
            assert_eq!(claimed.len(), 1, "only where the browser decided last");
            assert!(has_opted_out(Some(&user), OptOutRight::SaleSharing).await?);
            assert!(allows_sensitive_use(Some(&user)).await?);
            assert!(claim("abc", &ann).await?.is_empty(), "already claimed");
            assert_eq!(
                history(&user, Some(OptOutRight::SaleSharing)).await?.len(),
                2
            );

            opt_in(&browser, OptOutRight::SaleSharing, Details::default()).await?;
            assert!(can_ask_to_opt_in(&browser, OptOutRight::SaleSharing).await?);

            let record = OptOutRecord::query().first().await?.unwrap();
            assert!(record.delete().await.is_err(), "append-only");
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn gpc_signal_and_endpoint() {
    let app = app();
    let first = app.get("/").header("sec-gpc", "1").await;
    first.assert_status(200);
    assert!(
        first
            .headers()
            .get_all("set-cookie")
            .iter()
            .any(|cookie| cookie.to_str().unwrap_or_default().starts_with(COOKIE)),
        "a new visitor gets an anonymous id"
    );
    app.get("/")
        .with_cookies_from(&first)
        .header("sec-gpc", "1")
        .await
        .assert_status(200);

    let posted = app
        .post("/ccpa/opt-out")
        .with_cookies_from(&first)
        .header("content-type", "application/json")
        .body(json!({ "right": "limit_sensitive", "opted_out": true }).to_string())
        .await;
    posted.assert_status(201);
    let body: Value = serde_json::from_str(&posted.text()).unwrap();
    assert_eq!(body["action"], "opted_out");

    app.post("/ccpa/opt-out")
        .header("content-type", "application/json")
        .body(json!({ "right": "everything", "opted_out": true }).to_string())
        .await
        .assert_status(422);

    app.scope(async || {
        let records = OptOutRecord::query().get().await?;
        assert_eq!(records.len(), 2, "GPC recorded once");
        assert_eq!(records[0].source.as_deref(), Some("gpc"));
        assert_eq!(records[0].right, "sale_sharing");
        assert_eq!(records[1].source.as_deref(), Some("form"));
        assert_eq!(records[0].anonymous_id, records[1].anonymous_id);
        Ok::<(), laravel::Error>(())
    })
    .await
    .unwrap();
}
