//! Who gets in, and that orgs cannot reach each other.
//! Needs Postgres: set DATABASE_URL to a role that may create databases.

use axum::body::Body;
use axum::extract::{Form, State};
use axum::http::{Method, Request, Response, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD as BASE64;
use http_body_util::BodyExt;
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{
    ConnectSitesRequest, Connections, EventKind, Events, Members, Overview, Role,
    SaveMemberRequest, Session, SiteRole, Tokens, connect_sites_request,
};
use openwrt_mgmt_server::{App, Config, MIGRATOR, Provider, router};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const ORIGIN: &str = "https://portal.example";
const BOSS: &str = "boss@example.com";

/// Stands in for Google: hands out the claims once for the code `code`.
#[derive(Clone, Default)]
struct FakeGoogle(Arc<Mutex<Option<(Value, String)>>>);

async fn token(
    State(google): State<FakeGoogle>,
    Form(form): Form<HashMap<String, String>>,
) -> Json<Value> {
    let (claims, challenge) = google.0.lock().unwrap().take().unwrap();
    let hash = ring::digest::digest(&ring::digest::SHA256, form["code_verifier"].as_bytes());
    assert_eq!(BASE64.encode(hash), challenge);
    assert_eq!(form["client_secret"], "secret");
    assert_eq!(
        form["redirect_uri"],
        format!("{ORIGIN}/api/login/google/callback")
    );
    let payload = BASE64.encode(claims.to_string());
    Json(json!({ "id_token": format!("header.{payload}.signature") }))
}

struct Server {
    router: Router,
    google: FakeGoogle,
    db: PgPool,
}

impl Server {
    async fn start(db: PgPool, sign_ups: bool) -> Self {
        let google = FakeGoogle::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let fake = Router::new()
            .route("/token", post(token))
            .with_state(google.clone());
        tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });
        let mut provider = Provider::google("client".into(), "secret".into());
        provider.endpoints.as_mut().unwrap().token_endpoint = format!("http://{address}/token");
        let config = Config {
            public_url: ORIGIN.into(),
            admin_password: Some("correct horse battery".into()),
            provider: Some(provider),
            admin_emails: vec!["Boss@Example.com".into()],
            sign_ups,
            encryption_key: Some("5a".repeat(32)),
            ..Default::default()
        };
        let router = router(App::new(db.clone(), config).unwrap());
        Self { router, google, db }
    }

    async fn request(&self, request: Request<Body>) -> Response<Body> {
        self.router.clone().oneshot(request).await.unwrap()
    }

    /// Goes through the login. `Err` is the reason the portal shows.
    async fn log_in(&self, change: impl FnOnce(&mut Value)) -> Result<String, String> {
        let start = Request::get("/api/login/google").body(Body::empty());
        let start = self.request(start.unwrap()).await;
        let location = start.headers()[header::LOCATION].to_str().unwrap();
        let query = location.split_once('?').unwrap().1;
        assert_eq!(query.matches('?').count(), 0);
        let query: HashMap<String, String> = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let login = cookies(&start)["__Host-login"].clone();

        let mut answer = json!({
            "iss": "https://accounts.google.com",
            "aud": "client",
            "exp": 99_999_999_999_u64,
            "nonce": query["nonce"],
            "sub": "1",
            "email": BOSS,
            "email_verified": true,
            "name": "Someone",
            "state": query["state"],
        });
        change(&mut answer);
        let state = answer["state"].as_str().unwrap().to_string();
        *self.google.0.lock().unwrap() = Some((answer, query["code_challenge"].clone()));
        let back = Request::get(format!(
            "/api/login/google/callback?code=code&state={state}"
        ))
        .header(header::COOKIE, format!("__Host-login={login}"))
        .body(Body::empty());
        let back = self.request(back.unwrap()).await;
        let location = back.headers()[header::LOCATION].to_str().unwrap();
        match location.strip_prefix("/?login=") {
            Some(reason) => Err(reason.into()),
            None => Ok(format!(
                "__Host-session={}",
                cookies(&back)["__Host-session"]
            )),
        }
    }

    async fn log_in_as(&self, email: &str, id: &str) -> Result<String, String> {
        self.log_in(|claims| {
            claims["email"] = email.into();
            claims["sub"] = id.into();
        })
        .await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        who: &str,
        org: i64,
        message: impl Message,
    ) -> Response<Body> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, who)
            .header("Org", org)
            .body(Body::from(message.encode_to_vec()));
        self.request(request.unwrap()).await
    }

    async fn session(&self, who: &str) -> Session {
        let request = Request::get("/api/session").header(header::COOKIE, who);
        decode(self.request(request.body(Body::empty()).unwrap()).await).await
    }

    async fn invite(&self, who: &str, org: i64, email: &str, role: Role) -> StatusCode {
        let request = SaveMemberRequest {
            email: email.into(),
            role: role.into(),
            ..Default::default()
        };
        let response = self.send(Method::PUT, "/api/members", who, org, request);
        response.await.status()
    }

    async fn add_org(&self, name: &str) -> i64 {
        let query = "INSERT INTO org (name) VALUES ($1) RETURNING id";
        let query = sqlx::query_scalar(query).bind(name);
        query.fetch_one(&self.db).await.unwrap()
    }

    /// A program with an API key, speaking JSON.
    async fn program(
        &self,
        key: &str,
        method: Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, String) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()));
        let response = self.request(request.unwrap()).await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }
}

fn cookies(response: &Response<Body>) -> HashMap<String, String> {
    let all = response.headers().get_all(header::SET_COOKIE).iter();
    all.map(|c| {
        let (name, value) = c.to_str().unwrap().split_once('=').unwrap();
        assert!(value.contains("; Secure; HttpOnly; SameSite="));
        (name.into(), value.split(';').next().unwrap().into())
    })
    .collect()
}

async fn decode<T: Message + Default>(response: Response<Body>) -> T {
    assert_eq!(response.status(), StatusCode::OK);
    T::decode(response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn only_invited_people_get_in(db: PgPool) {
    let server = Server::start(db, false).await;
    let refused = || Err("refused".to_string());
    let failed = || Err("failed".to_string());

    // The answer has to be genuine, for this login and this application.
    type Change = fn(&mut Value);
    let tampered: [Change; 7] = [
        |c| c["iss"] = "https://evil.example".into(),
        |c| c["aud"] = "another client".into(),
        |c| c["exp"] = 1.into(),
        |c| c["nonce"] = "another login".into(),
        |c| c["email_verified"] = false.into(),
        |c| c["sub"] = "".into(),
        |c| c["state"] = "forged".into(),
    ];
    for change in tampered {
        assert_eq!(server.log_in(change).await, failed());
    }

    // The admin from the server's settings is in charge of everything.
    assert_eq!(server.log_in_as("ann@example.com", "2").await, refused());
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let session = server.session(&boss).await;
    assert!(session.operator && session.user == BOSS);
    let org = session.orgs[0].id;

    // An invitation is for the address, in any case, and then for that account.
    let invited = server
        .invite(&boss, org, " Ann@Example.com ", Role::Admin)
        .await;
    assert_eq!(invited, StatusCode::NO_CONTENT);
    let ann = server.log_in_as("ANN@example.com", "2").await.unwrap();
    assert!(!server.session(&ann).await.operator);
    // A new owner of the address is someone else.
    assert_eq!(server.log_in_as("ann@example.com", "3").await, refused());

    // She may invite others, but cannot leave the org without an admin.
    let ok = StatusCode::NO_CONTENT;
    assert_eq!(
        server
            .invite(&ann, org, "bob@example.com", Role::Viewer)
            .await,
        ok
    );
    let alone = server
        .invite(&ann, org, "ann@example.com", Role::Viewer)
        .await;
    assert_eq!(alone, StatusCode::BAD_REQUEST);
    let bob = server.log_in_as("bob@example.com", "4").await.unwrap();
    let not_admin = server
        .invite(&bob, org, "bob@example.com", Role::Admin)
        .await;
    assert_eq!(not_admin, StatusCode::FORBIDDEN);
    let peek = server
        .send(Method::GET, "/api/members", &bob, org, ())
        .await;
    assert_eq!(peek.status(), StatusCode::FORBIDDEN);
    let change = server.send(Method::POST, "/api/sites", &bob, org, ()).await;
    assert_eq!(change.status(), StatusCode::FORBIDDEN);

    // Removing someone logs them out at once.
    let members = server
        .send(Method::GET, "/api/members", &ann, org, ())
        .await;
    let members: Members = decode(members).await;
    let id = |email| {
        members
            .members
            .iter()
            .find(|m| m.email == email)
            .unwrap()
            .id
    };
    let path = format!("/api/members/{}", id("bob@example.com"));
    let removed = server.send(Method::DELETE, &path, &ann, org, ()).await;
    assert_eq!(removed.status(), ok);
    assert_eq!(server.session(&bob).await.user, "");
    assert_eq!(server.log_in_as("bob@example.com", "4").await, refused());

    // Logging out ends the session on the server too.
    server
        .send(Method::POST, "/api/logout", &ann, org, ())
        .await;
    assert_eq!(server.session(&ann).await.user, "");

    // The password does not work next to Google.
    let password = openwrt_mgmt_proto::portal::LoginRequest {
        password: "correct horse battery".into(),
    };
    let login = server
        .send(Method::POST, "/api/login", "", org, password)
        .await;
    assert_eq!(login.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn sign_ups_get_an_org_of_their_own(db: PgPool) {
    let server = Server::start(db, true).await;
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let again = server.log_in_as("ann@example.com", "2").await.unwrap();
    let session = server.session(&ann).await;
    assert_eq!(session.orgs, server.session(&again).await.orgs);
    assert_eq!((session.operator, session.orgs.len()), (false, 1));
    assert_eq!(session.orgs[0].name, "Someone");
    let create = server.send(Method::POST, "/api/orgs", &ann, session.orgs[0].id, ());
    assert_eq!(create.await.status(), StatusCode::FORBIDDEN);
}

/// Everything about a site or a router, by the paths of both.
fn things(site: &str, device: &str) -> Vec<(Method, String)> {
    vec![
        (Method::GET, site.into()),
        (Method::PUT, site.into()),
        (Method::DELETE, site.into()),
        (Method::GET, format!("{site}/preview")),
        (Method::GET, format!("{site}/channels")),
        (Method::POST, format!("{site}/channels")),
        (Method::POST, format!("{site}/token")),
        (Method::POST, format!("{site}/copy")),
        (Method::PUT, format!("{site}/blueprint")),
        (Method::POST, format!("{site}/blueprint")),
        (Method::DELETE, format!("{site}/blueprint")),
        (Method::PUT, format!("{site}/auto-update")),
        (Method::DELETE, format!("{site}/auto-update")),
        (Method::PUT, format!("{site}/rolling-updates")),
        (Method::DELETE, format!("{site}/rolling-updates")),
        (Method::PUT, format!("{site}/window")),
        (Method::DELETE, format!("{site}/window")),
        (Method::GET, device.into()),
        (Method::DELETE, device.into()),
        (Method::POST, format!("{device}/approve")),
        (Method::PUT, format!("{device}/settings")),
        (Method::GET, format!("{device}/import")),
        (Method::POST, format!("{device}/import")),
        (Method::POST, format!("{device}/cancel")),
        (Method::POST, format!("{device}/update")),
        (Method::POST, format!("{device}/scan")),
        (Method::GET, format!("{device}/metrics/1")),
        (Method::GET, format!("{site}/outages/24")),
        (Method::GET, format!("{site}/daily")),
        (Method::GET, format!("{device}/daily")),
        (Method::GET, format!("{site}/traffic/24")),
        (Method::GET, format!("{device}/events")),
        (Method::GET, format!("{device}/outages/24")),
        (
            Method::GET,
            format!("{site}/clients/02:00:00:00:00:01/metrics/1"),
        ),
        (
            Method::POST,
            format!("{device}/clients/02:00:00:00:00:01/disconnect"),
        ),
        (Method::GET, format!("{device}/revisions/1")),
        (Method::POST, format!("{device}/revisions/1/restore")),
        (Method::POST, format!("{device}/restart")),
        (Method::POST, format!("{device}/log")),
        (Method::POST, format!("{device}/openwrt")),
        (Method::GET, format!("{device}/switches")),
        (Method::POST, format!("{device}/switches")),
        (Method::PUT, format!("{device}/switches/1")),
        (Method::DELETE, format!("{device}/switches/1")),
        (Method::GET, format!("{device}/switches/1/changes")),
        (Method::GET, format!("{device}/switches/1/metrics/24")),
        (Method::POST, format!("{device}/openwrt/install")),
        (Method::POST, format!("{device}/revisions/1/start")),
        (Method::POST, format!("{device}/revisions/1/continue")),
        (Method::POST, format!("{device}/revisions/1/keep")),
        (Method::POST, format!("{device}/revisions/1/undo")),
        (Method::GET, format!("{device}/replace/1")),
        (Method::POST, format!("{device}/replace/1")),
        (Method::GET, format!("{device}/move/1")),
        (Method::POST, format!("{device}/move/1")),
    ]
}

fn blueprint_things(blueprint: &str) -> Vec<(Method, String)> {
    vec![
        (Method::GET, blueprint.into()),
        (Method::PUT, blueprint.into()),
        (Method::DELETE, blueprint.into()),
        (Method::GET, format!("{blueprint}/preview")),
    ]
}

/// Everything that someone could change.
async fn state(db: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT concat((SELECT string_agg(s::text, ';' ORDER BY id) FROM site s),
             (SELECT string_agg(b::text, ';' ORDER BY id) FROM blueprint b),
             (SELECT string_agg(d::text, ';' ORDER BY id) FROM device d),
             (SELECT string_agg(r::text, ';' ORDER BY device_id, number) FROM revision r),
             (SELECT string_agg(o::text, ';' ORDER BY id) FROM rollout o),
             (SELECT string_agg(a::text, ';' ORDER BY device_id) FROM awaited_client a),
             (SELECT string_agg(m::text, ';' ORDER BY account_id, org_id) FROM member m),
             (SELECT string_agg(l::text, ';' ORDER BY account_id, site_id) FROM site_member l),
             (SELECT string_agg(i::text, ';' ORDER BY id) FROM invitation i),
             (SELECT string_agg(w::text, ';' ORDER BY id) FROM switch w),
             (SELECT string_agg(k::text, ';' ORDER BY id) FROM api_key k),
             (SELECT string_agg(e::text, ';' ORDER BY id) FROM event e),
             (SELECT count(*) FROM enrollment_token))",
    )
    .fetch_one(db)
    .await
    .unwrap()
}

/// Everything about the org as a whole, or about several sites at once.
fn org_things() -> Vec<(Method, &'static str)> {
    vec![
        (Method::GET, "/api/metrics"),
        (Method::POST, "/api/sites"),
        (Method::POST, "/api/blueprints"),
        (Method::GET, "/api/connections"),
        (Method::PUT, "/api/connections"),
        (Method::GET, "/api/connections/preview"),
        (Method::GET, "/api/members"),
        (Method::PUT, "/api/members"),
        (Method::DELETE, "/api/members/1"),
        (Method::DELETE, "/api/invitations/1"),
        (Method::GET, "/api/keys"),
        (Method::POST, "/api/keys"),
        (Method::DELETE, "/api/keys/1"),
        (Method::GET, "/api/webhook"),
        (Method::PUT, "/api/webhook"),
        (Method::DELETE, "/api/webhook"),
        (Method::POST, "/api/webhook/test"),
        (Method::POST, "/api/orgs"),
        (Method::PUT, "/api/orgs/1"),
        (Method::DELETE, "/api/orgs/1"),
        (Method::GET, "/api/a-route-that-does-not-exist"),
    ]
}

/// What takes a role for the whole org, although it is about one site.
fn takes_org(method: &Method, path: &str) -> bool {
    path.ends_with("/copy")
        || path.ends_with("/blueprint")
        || path.starts_with("/api/blueprints/")
        || method == Method::DELETE
            && path.starts_with("/api/sites/")
            && path.matches('/').count() == 3
}

fn at(sites: &[(i64, Role)]) -> Vec<SiteRole> {
    let role = |(site_id, role): &(i64, Role)| SiteRole {
        site_id: *site_id,
        role: (*role).into(),
    };
    sites.iter().map(role).collect()
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn people_with_some_sites_learn_nothing_about_others(db: PgPool) {
    use openwrt_mgmt_proto::portal::{ApplyRequest, SaveSiteRequest, apply_request::Item};
    use openwrt_mgmt_proto::v1::{Report, TailscalePeer, TailscaleStatus};

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Ours").await;
    // Everything elsewhere has "hidden" in its name.
    let peer = TailscalePeer {
        name: "hidden-peer".into(),
        ..Default::default()
    };
    let inventory = Report {
        tailscale: Some(TailscaleStatus {
            peers: vec![peer],
            ..Default::default()
        }),
        ..Default::default()
    };
    let add = "INSERT INTO site (org_id, name) VALUES ($1, $2) RETURNING id";
    let router = "INSERT INTO device (org_id, site_id, public_key, approved, protocol_version,
         hostname, inventory) VALUES ($1, $2, sha256(convert_to($3, 'UTF8')), true, 5, $3::text, $4) RETURNING id";
    let mut added = Vec::new();
    for name in ["edited", "viewed", "hidden"] {
        let site: i64 = sqlx::query_scalar(add)
            .bind(org)
            .bind(name)
            .fetch_one(&db)
            .await
            .unwrap();
        let device: i64 = sqlx::query_scalar(router)
            .bind(org)
            .bind(site)
            .bind(format!("{name}-router"))
            .bind(inventory.encode_to_vec())
            .fetch_one(&db)
            .await
            .unwrap();
        added.push((site, device));
    }
    let [(edited, ours), (viewed, seen), (hidden, theirs)] = added[..] else {
        unreachable!()
    };
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO blueprint (org_id, name) VALUES ({org}, 'hidden-blueprint');
         UPDATE site SET blueprint_id = (SELECT id FROM blueprint) WHERE org_id = {org};
         INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config)
             SELECT org_id, id, 1, id, true, false, '' FROM device;
         INSERT INTO enrollment_token (sha256, org_id, site_id, expires_at, name)
             SELECT sha256(convert_to(name, 'UTF8')), org_id, id, now() + interval '1 day', name || '-token'
             FROM site WHERE org_id = {org};
         INSERT INTO outage (org_id, device_id, started_at) SELECT org_id, id, now() FROM device;
         INSERT INTO event (org_id, site_id, device_id, name, kind, actor, detail)
             SELECT org_id, site_id, id, hostname, 'EVENT_KIND_APPROVED', 'ann', '' FROM device
             UNION ALL SELECT org_id, site_id, id, hostname, kind, 'ann', 'hidden' FROM device,
                 unnest(ARRAY['EVENT_KIND_MOVED', 'EVENT_KIND_SETTINGS_COPIED',
                     'EVENT_KIND_BLUEPRINT_JOINED', 'EVENT_KIND_BLUEPRINT_LEFT',
                     'EVENT_KIND_BLUEPRINT_FOLLOWED', 'EVENT_KIND_SETTINGS_SAVED']) kind
             UNION ALL SELECT id, NULL, NULL, '', 'EVENT_KIND_WEBHOOK_SAVED', 'hidden', '' FROM org;
         -- It took the place of one that is here.
         INSERT INTO device (org_id, site_id, public_key, approved, hostname, archived_at, replaced_by)
             VALUES ({org}, {edited}, 'old', false, 'old-router', now(), {theirs})"
    )))
    .execute(&db)
    .await
    .unwrap();

    let invite = SaveMemberRequest {
        email: "ann@example.com".into(),
        sites: at(&[(edited, Role::Editor), (viewed, Role::Viewer)]),
        ..Default::default()
    };
    let invited = server.send(Method::PUT, "/api/members", &boss, org, invite);
    assert_eq!(invited.await.status(), StatusCode::NO_CONTENT);
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let membership = server.session(&ann).await.orgs.remove(0);
    assert_eq!(membership.role(), Role::Unspecified);
    let roles = at(&[(edited, Role::Editor), (viewed, Role::Viewer)]);
    assert_eq!(membership.sites, roles);

    let ask = async |method: &Method, path: &str| {
        let response = server.send(method.clone(), path, &ann, org, ()).await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    };
    let paths = |site: i64, device: i64| {
        things(
            &format!("/api/sites/{site}"),
            &format!("/api/devices/{device}"),
        )
    };
    let blueprint: i64 = sqlx::query_scalar("SELECT id FROM blueprint")
        .fetch_one(&db)
        .await
        .unwrap();
    let before = state(&db).await;
    // Which the test below would find.
    let path = format!("/api/devices/{ours}");
    let whole = server.send(Method::GET, &path, &boss, org, ()).await;
    let whole = whole.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&whole).contains("hidden-peer"));

    // What is elsewhere is as if it was not there.
    let nowhere = paths(999_999, 999_999);
    for ((method, path), (_, missing)) in paths(hidden, theirs).iter().zip(&nowhere) {
        let answer = ask(method, path).await;
        let expected = match takes_org(method, path) {
            true => StatusCode::FORBIDDEN,
            false => StatusCode::NOT_FOUND,
        };
        assert_eq!(answer.0, expected, "{method} {path}");
        assert_eq!(answer, ask(method, missing).await, "{method} {path}");
    }
    for id in [blueprint, 999_999] {
        for (method, path) in blueprint_things(&format!("/api/blueprints/{id}")) {
            assert_eq!(ask(&method, &path).await.0, StatusCode::FORBIDDEN, "{path}");
        }
    }
    for (method, path) in org_things() {
        let status = ask(&method, path).await.0;
        let expected = match path.ends_with("not-exist") {
            true => StatusCode::NOT_FOUND,
            false => StatusCode::FORBIDDEN,
        };
        assert_eq!(status, expected, "{method} {path}");
    }
    // The other place of a move or a replacement, too.
    for (method, path) in [
        (Method::GET, format!("/api/devices/{ours}/move/")),
        (Method::POST, format!("/api/devices/{ours}/move/")),
        (Method::GET, format!("/api/devices/{ours}/replace/")),
        (Method::POST, format!("/api/devices/{ours}/replace/")),
    ] {
        let target = if path.contains("move") {
            hidden
        } else {
            theirs
        };
        let answer = ask(&method, &format!("{path}{target}")).await;
        assert_eq!(answer.0, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(answer, ask(&method, &format!("{path}999999")).await);
    }

    // Viewers of a site change nothing there, whatever they are elsewhere.
    for (method, path) in paths(viewed, seen) {
        let (status, body) = ask(&method, &path).await;
        if method != Method::GET || takes_org(&method, &path) {
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        } else {
            assert_ne!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
        }
    }
    let to_viewed = format!("/api/devices/{ours}/move/{viewed}");
    assert_eq!(
        ask(&Method::POST, &to_viewed).await.0,
        StatusCode::FORBIDDEN
    );
    let apply = async |device_id: i64| {
        let item = Item {
            device_id,
            ..Default::default()
        };
        let request = ApplyRequest {
            items: vec![item],
            ..Default::default()
        };
        let response = server.send(Method::POST, "/api/apply", &ann, org, request);
        let response = response.await;
        let status = response.status();
        (
            status,
            response.into_body().collect().await.unwrap().to_bytes(),
        )
    };
    assert_eq!(apply(theirs).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(apply(theirs).await, apply(999_999).await);
    let token = async |site: i64| -> i64 {
        let query = "SELECT id FROM enrollment_token WHERE site_id = $1";
        sqlx::query_scalar(query)
            .bind(site)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    for (id, expected) in [
        (token(hidden).await, StatusCode::NOT_FOUND),
        (999_999, StatusCode::NOT_FOUND),
        (token(viewed).await, StatusCode::FORBIDDEN),
    ] {
        let path = format!("/api/tokens/{id}");
        assert_eq!(ask(&Method::DELETE, &path).await.0, expected);
    }
    // Neither whether a name is taken.
    for name in ["hidden", "free"] {
        let request = SaveSiteRequest {
            name: name.into(),
            ..Default::default()
        };
        let path = format!("/api/sites/{edited}");
        let renamed = server.send(Method::PUT, &path, &ann, org, request).await;
        assert_eq!(renamed.status(), StatusCode::BAD_REQUEST);
        let why = renamed.into_body().collect().await.unwrap().to_bytes();
        assert!(why.starts_with(b"Only people with access"), "{why:?}");
    }
    assert_eq!(state(&db).await, before);

    // Nothing that they can read is about anything else.
    let mut lists: Vec<(Method, String)> =
        ["overview", "clients", "events", "outages/24", "tokens"]
            .iter()
            .map(|path| (Method::GET, format!("/api/{path}")))
            .collect();
    lists.extend(paths(edited, ours));
    lists.extend(paths(viewed, seen));
    for (method, path) in lists.iter().filter(|(m, _)| m == Method::GET) {
        let (_, body) = ask(method, path).await;
        assert!(!body.contains("hidden"), "{path}: {body:?}");
    }
    let get = async |path: &str| server.send(Method::GET, path, &ann, org, ()).await;
    let overview: Overview = decode(get("/api/overview").await).await;
    assert_eq!((overview.sites.len(), overview.devices.len()), (2, 2));
    assert!(overview.blueprints.is_empty());
    assert!(overview.sites.iter().all(|s| s.blueprint_id == 0));
    assert_eq!(overview.archived[0].replaced_by, None);
    let events: Events = decode(get("/api/events").await).await;
    assert_eq!(events.events.len(), 4, "{events:?}");
    let tokens: Tokens = decode(get("/api/tokens").await).await;
    assert_eq!(tokens.tokens.len(), 2);
    let outages: openwrt_mgmt_proto::portal::Outages = decode(get("/api/outages/24").await).await;
    assert_eq!(outages.outages.len(), 2);
    assert_eq!(outages.availability.len(), 2);

    // A router brings what it was in another site, but not for them.
    let moved = "UPDATE device SET site_id = $2 WHERE id = $1";
    let moved = sqlx::query(moved).bind(theirs).bind(edited);
    moved.execute(&db).await.unwrap();
    let device = format!("/api/devices/{theirs}");
    let detail = async |who: &str| -> openwrt_mgmt_proto::portal::DeviceDetail {
        decode(server.send(Method::GET, &device, who, org, ()).await).await
    };
    assert_eq!(detail(&boss).await.revisions.len(), 1);
    assert_eq!(detail(&ann).await.revisions.len(), 0);
    for (method, path) in [
        (Method::GET, format!("{device}/revisions/1")),
        (Method::GET, format!("{device}/revisions/0")),
        (Method::POST, format!("{device}/revisions/1/restore")),
    ] {
        assert_eq!(ask(&method, &path).await.0, StatusCode::NOT_FOUND, "{path}");
    }
    let past: Events = decode(get(&format!("{device}/events")).await).await;
    assert!(past.events.is_empty());

    // The same requests work where they are an editor. The router goes last.
    let (removals, others): (Vec<_>, Vec<_>) = paths(edited, ours)
        .into_iter()
        .partition(|(method, path)| *method == Method::DELETE && path.contains("devices"));
    for (method, path) in others.into_iter().chain(removals) {
        // An empty change of the site has no name.
        let (status, body) = ask(&method, &path).await;
        assert_eq!(
            status == StatusCode::FORBIDDEN,
            takes_org(&method, &path),
            "{method} {path}: {status} {body}"
        );
    }
    let left = "SELECT count(*) FROM device WHERE id = $1";
    let left: i64 = sqlx::query_scalar(left)
        .bind(ours)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_change_for_more_sites_is_not_theirs_to_decide(db: PgPool) {
    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Ours").await;
    let run = async |sql: String| {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&db)
            .await
            .unwrap();
    };
    run(format!(
        "INSERT INTO site (org_id, name) VALUES ({org}, 'A'), ({org}, 'B');
         INSERT INTO device (org_id, site_id, public_key, approved, hostname)
             SELECT org_id, id, sha256(id::text::bytea), true, name FROM site WHERE org_id = {org};
         INSERT INTO rollout (id, org_id, works_since, held, undo_minutes, undo_at)
             VALUES (1, {org}, now(), true, 15, now() + interval '1 hour');
         INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config, state)
             SELECT org_id, id, 1, 1, hostname = 'A', false, '',
                 CASE hostname WHEN 'A' THEN 'applied' ELSE 'queued' END FROM device"
    ))
    .await;
    let ids: Vec<(i64, i64)> = sqlx::query_as("SELECT site_id, id FROM device ORDER BY hostname")
        .fetch_all(&db)
        .await
        .unwrap();
    let [(a, first), (b, second)] = ids[..] else {
        unreachable!()
    };
    let limit = async |sites: &[(i64, Role)]| {
        let request = SaveMemberRequest {
            email: "ann@example.com".into(),
            sites: at(sites),
            ..Default::default()
        };
        let saved = server
            .send(Method::PUT, "/api/members", &boss, org, request)
            .await;
        assert_eq!(saved.status(), StatusCode::NO_CONTENT);
    };
    limit(&[(a, Role::Editor)]).await;
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let post = async |device: i64, what: &str| {
        let path = format!("/api/devices/{device}/{what}");
        server
            .send(Method::POST, &path, &ann, org, ())
            .await
            .status()
    };
    let decisions = ["continue", "keep", "undo"].map(|w| format!("revisions/1/{w}"));
    let before = state(&db).await;
    for what in decisions.iter().map(String::as_str).chain(["cancel"]) {
        assert_eq!(post(first, what).await, StatusCode::FORBIDDEN, "{what}");
    }
    let path = format!("/api/devices/{first}");
    let removed = server.send(Method::DELETE, &path, &ann, org, ()).await;
    assert_eq!(removed.status(), StatusCode::FORBIDDEN);
    assert_eq!(state(&db).await, before);

    // From the other side, which router goes first is a secret, but they can step out.
    limit(&[(b, Role::Editor)]).await;
    let overview = server
        .send(Method::GET, "/api/overview", &ann, org, ())
        .await;
    let overview: Overview = decode(overview).await;
    assert_eq!(overview.devices.len(), 1);
    assert_eq!(overview.devices[0].rollout.as_ref().unwrap().first, 0);
    assert_eq!(
        post(second, "revisions/1/keep").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(post(second, "cancel").await, StatusCode::NO_CONTENT);

    // Seeing the other site is not enough, editing both is.
    limit(&[(a, Role::Editor), (b, Role::Viewer)]).await;
    assert_eq!(post(first, "revisions/1/keep").await, StatusCode::FORBIDDEN);
    limit(&[(a, Role::Editor), (b, Role::Editor)]).await;
    assert_eq!(
        post(first, "revisions/1/keep").await,
        StatusCode::NO_CONTENT
    );
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn access_to_sites_comes_and_goes(db: PgPool) {
    use openwrt_mgmt_proto::portal::{ApiKeys, CreateApiKeyRequest};
    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let ours = server.add_org("Ours").await;
    let other = server.add_org("Other").await;
    let site = async |org: i64, name: &str| -> i64 {
        let query = "INSERT INTO site (org_id, name) VALUES ($1, $2) RETURNING id";
        let query = sqlx::query_scalar(query).bind(org).bind(name);
        query.fetch_one(&db).await.unwrap()
    };
    let (a, b, c) = (
        site(ours, "A").await,
        site(ours, "B").await,
        site(ours, "C").await,
    );
    let foreign = site(other, "Foreign").await;
    let save = async |who: &str, email: &str, role: Role, sites: &[(i64, Role)], remove_keys| {
        let request = SaveMemberRequest {
            email: email.into(),
            role: role.into(),
            sites: at(sites),
            remove_keys,
        };
        server
            .send(Method::PUT, "/api/members", who, ours, request)
            .await
            .status()
    };
    let ann = "ann@example.com";
    let (ok, bad) = (StatusCode::NO_CONTENT, StatusCode::BAD_REQUEST);
    let none = Role::Unspecified;
    for (role, sites, expected) in [
        (none, vec![], bad),
        (Role::Viewer, vec![(a, Role::Viewer)], bad),
        (none, vec![(a, Role::Admin)], bad),
        (none, vec![(a, none)], bad),
        (none, vec![(a, Role::Viewer), (a, Role::Editor)], bad),
        (none, vec![(foreign, Role::Viewer)], StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            save(&boss, ann, role, &sites, false).await,
            expected,
            "{sites:?}"
        );
    }
    assert_eq!(server.log_in_as(ann, "2").await, Err("refused".into()));

    // An invitation can still become another one.
    assert_eq!(save(&boss, ann, Role::Admin, &[], false).await, ok);
    assert_eq!(
        save(
            &boss,
            ann,
            none,
            &[(a, Role::Viewer), (b, Role::Editor)],
            false
        )
        .await,
        ok
    );
    let people = async || -> Members {
        decode(
            server
                .send(Method::GET, "/api/members", &boss, ours, ())
                .await,
        )
        .await
    };
    let invitation = people().await.invitations.remove(0);
    assert_eq!(invitation.role(), none);
    assert_eq!(
        invitation.sites,
        at(&[(a, Role::Viewer), (b, Role::Editor)])
    );
    let hers = server.log_in_as(ann, "2").await.unwrap();
    let sees = async |who: &str| -> Option<Vec<i64>> {
        let overview = server
            .send(Method::GET, "/api/overview", who, ours, ())
            .await;
        if overview.status() != StatusCode::OK {
            return None;
        }
        let overview: Overview = decode(overview).await;
        Some(overview.sites.iter().map(|s| s.id).collect())
    };
    assert_eq!(sees(&hers).await, Some(vec![a, b]));
    let member = people().await.members.remove(0);
    assert_eq!(member.sites, at(&[(a, Role::Viewer), (b, Role::Editor)]));

    // To the whole org and back, at once. Keys work for all of it, so they can go.
    assert_eq!(save(&boss, ann, Role::Admin, &[], false).await, ok);
    assert_eq!(sees(&hers).await, Some(vec![a, b, c]));
    let left = "SELECT count(*) FROM site_member";
    let left: i64 = sqlx::query_scalar(left).fetch_one(&db).await.unwrap();
    assert_eq!(left, 0);
    let key = CreateApiKeyRequest {
        name: "hers".into(),
        role: Role::Viewer.into(),
        expires_in_days: 1,
    };
    let key = server
        .send(Method::POST, "/api/keys", &hers, ours, key)
        .await;
    assert_eq!(key.status(), StatusCode::OK);
    let keys = async || {
        let keys = server.send(Method::GET, "/api/keys", &boss, ours, ()).await;
        decode::<ApiKeys>(keys).await.keys
    };
    let only_c = [(c, Role::Editor)];
    assert_eq!(
        save(&hers, ann, none, &only_c, false).await,
        bad,
        "the last admin"
    );
    assert_eq!(save(&boss, ann, none, &only_c, false).await, ok);
    assert_eq!(keys().await[0].member, Some(member.id));
    assert_eq!(sees(&hers).await, Some(vec![c]));
    assert_eq!(
        save(&hers, ann, Role::Admin, &[], false).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(save(&boss, ann, none, &only_c, true).await, ok);
    assert!(keys().await.is_empty());

    // Without the site, she has nothing, and nor has who was only invited to it.
    assert_eq!(
        save(&boss, "bob@example.com", none, &only_c, false).await,
        ok
    );
    assert_eq!(
        save(
            &boss,
            "cay@example.com",
            none,
            &[(b, Role::Viewer), (c, Role::Viewer)],
            false
        )
        .await,
        ok
    );
    let remove = async |site: i64| {
        let path = format!("/api/sites/{site}");
        server
            .send(Method::DELETE, &path, &boss, ours, ())
            .await
            .status()
    };
    assert_eq!(remove(a).await, ok);
    assert_eq!(sees(&hers).await, Some(vec![c]));
    assert_eq!(remove(c).await, ok);
    assert_eq!(sees(&hers).await, None);
    assert_eq!(server.session(&hers).await.user, "");
    assert_eq!(server.log_in_as(ann, "2").await, Err("refused".into()));
    assert_eq!(
        server.log_in_as("bob@example.com", "3").await,
        Err("refused".into())
    );
    let cay = server.log_in_as("cay@example.com", "4").await.unwrap();
    assert_eq!(sees(&cay).await, Some(vec![b]));
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM event ORDER BY id DESC LIMIT 4")
        .fetch_all(&db)
        .await
        .unwrap();
    let expected = [
        EventKind::MemberJoined,
        EventKind::InvitationRemoved,
        EventKind::MemberRemoved,
        EventKind::SiteRemoved,
    ];
    assert_eq!(kinds, expected.map(|k| k.as_str_name()));

    // Taken away by hand.
    let path = format!("/api/members/{}", people().await.members[0].id);
    let removed = server.send(Method::DELETE, &path, &boss, ours, ()).await;
    assert_eq!(removed.status(), ok);
    assert_eq!(server.session(&cay).await.user, "");
}

/// The last release does not know about access to single sites. `mise run previous` tries that
/// with the release itself, this is what it relies on.
#[sqlx::test(migrator = "MIGRATOR")]
async fn an_older_server_lets_nobody_see_more(db: PgPool) {
    let run = async |sql: &'static str| sqlx::raw_sql(sql).execute(&db).await;
    run("INSERT INTO site (org_id, name) SELECT id, 'A' FROM org;
         INSERT INTO account (google_id, email) VALUES ('2', 'ann@example.com');
         INSERT INTO site_member SELECT account.id, site.id, 'viewer' FROM account, site;
         INSERT INTO invitation (org_id, email, role) SELECT id, 'ann@example.com', 'sites' FROM org")
        .await
        .unwrap();
    let count =
        async |sql: &'static str| -> i64 { sqlx::query_scalar(sql).fetch_one(&db).await.unwrap() };
    assert_eq!(count("SELECT count(*) FROM member").await, 0);
    let accept = "INSERT INTO member (org_id, account_id, role)
        SELECT org_id, account.id, role FROM invitation JOIN account USING (email)";
    assert!(run(accept).await.is_err());
    // An admin there gives her access to all of it, and takes it away again.
    run("INSERT INTO member SELECT org.id, account.id, 'viewer' FROM org, account; DELETE FROM member")
        .await
        .unwrap();
    assert_eq!(count("SELECT count(*) FROM site_member").await, 0);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn orgs_cannot_reach_each_other(db: PgPool) {
    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let ours = server.add_org("Ours").await;
    let theirs = server.add_org("Theirs").await;
    server
        .invite(&boss, ours, "ann@example.com", Role::Admin)
        .await;
    server
        .invite(&boss, theirs, "eve@example.com", Role::Admin)
        .await;
    server.log_in_as("ann@example.com", "2").await.unwrap();
    server
        .invite(&boss, ours, "open@example.com", Role::Viewer)
        .await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO site (org_id, name) VALUES ({ours}, 'Home'), ({theirs}, 'Home');
         INSERT INTO device (org_id, site_id, public_key, approved, protocol_version, hostname)
             SELECT org_id, id, sha256(id::text::bytea), true, 2, 'router' FROM site;
         INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config)
             SELECT org_id, id, 1, id, true, false, '' FROM device;
         INSERT INTO rollout (id, org_id, works_since, held, undo_minutes, undo_at)
             SELECT id, org_id, now(), true, 15, now() + interval '1 hour' FROM device;
         INSERT INTO blueprint (org_id, name) VALUES ({ours}, 'Shared'), ({theirs}, 'Shared');
         INSERT INTO awaited_client (device_id, mac, wifi) SELECT id, 'x', true FROM device;
         INSERT INTO api_key (org_id, sha256, name, role, created_by)
             VALUES ({ours}, 'x', 'ours', 'viewer', '');
         INSERT INTO enrollment_token (sha256, org_id, site_id, expires_at, name)
             SELECT id::text::bytea, org_id, id, now() + interval '1 day', 'Image' FROM site;
         INSERT INTO switch (device_id, address)
             SELECT id, '10.0.0.2' FROM device WHERE org_id = {ours};"
    )))
    .execute(&db)
    .await
    .unwrap();
    let one = async |query: &str| -> i64 {
        let query = sqlx::AssertSqlSafe(query.to_string());
        sqlx::query_scalar(query).fetch_one(&db).await.unwrap()
    };
    let site = one(&format!("SELECT id FROM site WHERE org_id = {ours}")).await;
    let device = one(&format!("SELECT id FROM device WHERE org_id = {ours}")).await;
    let query = format!("SELECT id FROM blueprint WHERE org_id = {ours}");
    let blueprint = one(&query).await;
    let ann_id = one("SELECT id FROM account WHERE email = 'ann@example.com'").await;
    let key = one("SELECT id FROM api_key").await;
    let query = format!("SELECT id FROM enrollment_token WHERE org_id = {ours}");
    let token = one(&query).await;
    let invitation = one("SELECT id FROM invitation WHERE email = 'open@example.com'").await;
    let state = async || state(&db).await;
    let eve = server.log_in_as("eve@example.com", "9").await.unwrap();
    let before = state().await;
    let overview = server
        .send(Method::GET, "/api/overview", &eve, theirs, ())
        .await;
    let overview: Overview = decode(overview).await;
    assert_eq!((overview.sites.len(), overview.devices.len()), (1, 1));
    assert!(overview.sites[0].id != site && overview.devices[0].id != device);

    let metrics = async |org: i64| {
        let response = server.send(Method::GET, "/api/metrics", &eve, org, ());
        let response = response.await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    };
    let (status, text) = metrics(theirs).await;
    assert_eq!(status, StatusCode::OK);
    let online = "openwrt_mgmt_router_online{";
    assert_eq!(text.lines().filter(|l| l.starts_with(online)).count(), 1);
    assert!(text.contains("org=\"Theirs\"") && !text.contains("org=\"Ours\""));
    assert!(!text.contains(&format!("{{id=\"{device}\"")));
    assert_eq!(metrics(ours).await.0, StatusCode::FORBIDDEN);
    let tokens = server.send(Method::GET, "/api/tokens", &eve, theirs, ());
    let tokens: Tokens = decode(tokens.await).await;
    assert_eq!(tokens.tokens.len(), 1);
    assert_ne!(tokens.tokens[0].id, token);
    let revoke = format!("/api/tokens/{token}");
    let revoke = server.send(Method::DELETE, &revoke, &eve, theirs, ()).await;
    assert_eq!(revoke.status(), StatusCode::NOT_FOUND);
    let connections = server.send(Method::GET, "/api/connections", &eve, theirs, ());
    let connections: Connections = decode(connections.await).await;
    assert_eq!(connections.sites.len(), 1);
    assert!(!format!("{connections:?}").contains(&format!("id: {site},")));
    let preview = server.send(Method::GET, "/api/connections/preview", &eve, theirs, ());
    assert_eq!(preview.await.status(), StatusCode::OK);
    let connect = ConnectSitesRequest {
        sites: vec![connect_sites_request::Site {
            id: site,
            ..Default::default()
        }],
        ..Default::default()
    };
    let connect = server.send(Method::PUT, "/api/connections", &eve, theirs, connect);
    assert_eq!(connect.await.status(), StatusCode::NOT_FOUND);
    // Inviting her was an event there, and one in the other org.
    let events = server.send(Method::GET, "/api/events", &eve, theirs, ());
    let events: Events = decode(events.await).await;
    assert_eq!(events.events.len(), 2, "{events:?}");
    assert!(events.events.iter().all(|e| !e.detail.contains("ann")));
    for path in [
        "/api/events",
        "/api/outages/24",
        "/api/tokens",
        "/api/connections",
        "/api/connections/preview",
    ] {
        let peek = server.send(Method::GET, path, &eve, ours, ()).await;
        assert_eq!(peek.status(), StatusCode::FORBIDDEN);
    }

    let (site, device) = (
        format!("/api/sites/{site}"),
        format!("/api/devices/{device}"),
    );
    let mut things = things(&site, &device);
    things.extend(blueprint_things(&format!("/api/blueprints/{blueprint}")));
    for (method, path) in &things {
        // As her own org, the things do not exist. As theirs, she has no access.
        let own = server.send(method.clone(), path, &eve, theirs, ()).await;
        assert_eq!(own.status(), StatusCode::NOT_FOUND, "{method} {path}");
        let other = server.send(method.clone(), path, &eve, ours, ()).await;
        assert_eq!(other.status(), StatusCode::FORBIDDEN, "{method} {path}");
    }
    use openwrt_mgmt_proto::portal::{
        AddBlueprintRequest, ApplyRequest, CopySettingsRequest, JoinBlueprintRequest,
        apply_request::Item,
    };
    assert_eq!(overview.blueprints.len(), 1);
    assert_ne!(overview.blueprints[0].id, blueprint);
    let own = format!("/api/sites/{}/blueprint", overview.sites[0].id);
    let join = server.send(
        Method::PUT,
        &own,
        &eve,
        theirs,
        JoinBlueprintRequest { blueprint },
    );
    assert_eq!(join.await.status(), StatusCode::NOT_FOUND);
    let add = AddBlueprintRequest {
        name: "Copy".into(),
        from_site: site.rsplit('/').next().unwrap().parse().unwrap(),
    };
    let add = server.send(Method::POST, "/api/blueprints", &eve, theirs, add);
    assert_eq!(add.await.status(), StatusCode::NOT_FOUND);
    let own = format!("/api/sites/{}/copy", overview.sites[0].id);
    let copy = CopySettingsRequest {
        from: site.rsplit('/').next().unwrap().parse().unwrap(),
    };
    let copy = server.send(Method::POST, &own, &eve, theirs, copy);
    assert_eq!(copy.await.status(), StatusCode::NOT_FOUND);
    // Neither through a router of her own.
    let own = format!("/api/devices/{}/switches/1", overview.devices[0].id);
    let save = openwrt_mgmt_proto::portal::SaveSwitchRequest {
        address: "10.0.0.3".into(),
        password: "x".into(),
    };
    let changes = format!("{own}/changes");
    let metrics = format!("{own}/metrics/24");
    for (method, path) in [
        (Method::PUT, &own),
        (Method::DELETE, &own),
        (Method::GET, &changes),
        (Method::GET, &metrics),
    ] {
        let tried = server.send(method.clone(), path, &eve, theirs, save.clone());
        assert_eq!(tried.await.status(), StatusCode::NOT_FOUND, "{method}");
    }
    let device: i64 = device.rsplit('/').next().unwrap().parse().unwrap();
    let item = Item {
        device_id: device,
        ..Default::default()
    };
    let apply = ApplyRequest {
        items: vec![item],
        ..Default::default()
    };
    let apply = server
        .send(Method::POST, "/api/apply", &eve, theirs, apply)
        .await;
    assert_eq!(apply.status(), StatusCode::BAD_REQUEST);
    // These say nothing about whether the thing exists.
    for path in [
        format!("/api/keys/{key}"),
        format!("/api/members/{ann_id}"),
        format!("/api/invitations/{invitation}"),
        format!("/api/session/invitations/{invitation}"),
    ] {
        server.send(Method::DELETE, &path, &eve, theirs, ()).await;
    }
    for (method, path) in [(Method::POST, "/api/orgs"), (Method::DELETE, "/api/orgs/1")] {
        let response = server.send(method, path, &eve, theirs, ()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(state().await, before);

    // The same request works for the owner, so the paths above are right.
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let read = |path: &str| path.ends_with("/1") || path.ends_with("preview");
    for (method, path) in things.iter().filter(|(m, p)| m == Method::GET && !read(p)) {
        let response = server.send(method.clone(), path, &ann, ours, ()).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn every_change_leaves_an_event_in_its_org(db: PgPool) {
    use openwrt_mgmt_proto::portal::{
        AddBlueprintRequest, AddSiteRequest, AddTokenRequest, ApplyRequest, CopySettingsRequest,
        CreateApiKeyRequest, FollowRequest, ImportRequest, JoinBlueprintRequest, Preview,
        RestoreRequest, SaveOrgRequest, SaveSiteRequest, SaveWebhookRequest, Window,
        apply_request::Item,
    };
    use openwrt_mgmt_proto::settings::{DeviceSettings, SiteSettings, WebhookFormat};
    use openwrt_mgmt_proto::v1::{Option as UciOption, Report, Section, option::Value};

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let ours = server.add_org("Ours").await;
    let radio = |name: &str, value: &str| UciOption {
        name: name.into(),
        value: Some(Value::Scalar(value.into())),
        ..Default::default()
    };
    let radio = Section {
        r#type: "wifi-device".into(),
        name: "radio0".into(),
        options: vec![radio("band", "5g"), radio("country", "CH")],
        ..Default::default()
    };
    let inventory = Report {
        radios: vec![radio],
        lan_device: "br-lan".into(),
        ..Default::default()
    };
    // The router of another org next to it.
    let device = "WITH home AS (INSERT INTO site (org_id, name)
             SELECT id, 'Home' FROM org ORDER BY id RETURNING id, org_id),
         added AS (INSERT INTO device (org_id, site_id, public_key, protocol_version, hostname,
                 agent_version, inventory)
             SELECT org_id, id, sha256(id::text::bytea), 5, 'router', '0.0.1', $2 FROM home
             RETURNING id, org_id, site_id)
         SELECT site_id, id FROM added WHERE org_id = $1";
    let (site_id, device_id): (i64, i64) = sqlx::query_as(device)
        .bind(ours)
        .bind(inventory.encode_to_vec())
        .fetch_one(&db)
        .await
        .unwrap();
    let site = format!("/api/sites/{site_id}");
    let device = format!("/api/devices/{device_id}");
    let id_of = async |query: &'static str| -> i64 {
        sqlx::query_scalar(query).fetch_one(&db).await.unwrap()
    };

    let last = std::cell::Cell::new(0_i64);
    let used = std::cell::RefCell::new(Vec::new());
    // Sends a request, and says which events that led to.
    let expect = async |who: &str, method: Method, path: &str, body: Vec<u8>, kind: EventKind| {
        used.borrow_mut().push((method.clone(), path.to_string()));
        let request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, who)
            .header("Org", ours)
            .body(Body::from(body));
        let response = server.request(request.unwrap()).await;
        let status = response.status();
        let text = response.into_body().collect().await.unwrap().to_bytes();
        assert!(status.is_success(), "{method} {path}: {status} {text:?}");
        let events: Vec<(i64, i64, String, String)> =
            sqlx::query_as("SELECT id, org_id, kind, actor FROM event WHERE id > $1 ORDER BY id")
                .bind(last.get())
                .fetch_all(&db)
                .await
                .unwrap();
        let [(id, org, name, actor)] = events.as_slice() else {
            panic!("{method} {path}: {events:?}");
        };
        last.set(*id);
        assert_eq!(
            (name.as_str(), !actor.is_empty()),
            (kind.as_str_name(), true)
        );
        *org
    };
    let ann = async |method, path: &str, body: Vec<u8>, kind| {
        let org = expect(&boss, method, path, body, kind).await;
        assert_eq!(org, ours, "{path}");
    };
    let none = Vec::new;
    let (put, post, delete) = (|| Method::PUT, || Method::POST, || Method::DELETE);

    // Who has access.
    let member = SaveMemberRequest {
        email: "ann@example.com".into(),
        role: Role::Admin.into(),
        ..Default::default()
    };
    let member = member.encode_to_vec();
    ann(
        put(),
        "/api/members",
        member.clone(),
        EventKind::MemberSaved,
    )
    .await;
    let invitation = id_of("SELECT id FROM invitation").await;
    let path = format!("/api/invitations/{invitation}");
    ann(delete(), &path, none(), EventKind::InvitationRemoved).await;
    ann(
        put(),
        "/api/members",
        member.clone(),
        EventKind::MemberSaved,
    )
    .await;
    server.log_in_as("ann@example.com", "2").await.unwrap();
    let joined = id_of("SELECT max(id) FROM event").await;
    let kind = "SELECT kind FROM event ORDER BY id DESC LIMIT 1";
    let kind: String = sqlx::query_scalar(kind).fetch_one(&db).await.unwrap();
    assert_eq!(kind, EventKind::MemberJoined.as_str_name());
    last.set(joined);
    let account = id_of("SELECT id FROM account WHERE email = 'ann@example.com'").await;
    let path = format!("/api/members/{account}");
    ann(delete(), &path, none(), EventKind::MemberRemoved).await;
    // Admins of the server are asked like anyone with an org.
    for (method, kind) in [
        (delete(), EventKind::InvitationDeclined),
        (post(), EventKind::MemberJoined),
    ] {
        let invite = SaveMemberRequest {
            email: BOSS.into(),
            role: Role::Viewer.into(),
            ..Default::default()
        };
        let invite = invite.encode_to_vec();
        ann(put(), "/api/members", invite, EventKind::MemberSaved).await;
        let earlier = "UPDATE invitation SET created_at = now() - interval '1 day'";
        sqlx::query(earlier).execute(&db).await.unwrap();
        let invitation = id_of("SELECT id FROM invitation").await;
        let path = format!("/api/session/invitations/{invitation}");
        ann(method, &path, none(), kind).await;
    }
    let key = CreateApiKeyRequest {
        name: "script".into(),
        role: Role::Viewer.into(),
        expires_in_days: 0,
    };
    ann(
        post(),
        "/api/keys",
        key.encode_to_vec(),
        EventKind::KeyAdded,
    )
    .await;
    let path = format!("/api/keys/{}", id_of("SELECT id FROM api_key").await);
    ann(delete(), &path, none(), EventKind::KeyRemoved).await;
    let name = |name: &str| SaveOrgRequest { name: name.into() }.encode_to_vec();
    let path = format!("/api/orgs/{ours}");
    ann(put(), &path, name("New"), EventKind::OrgRenamed).await;
    let org = expect(
        &boss,
        post(),
        "/api/orgs",
        name("More"),
        EventKind::OrgAdded,
    )
    .await;
    assert_eq!(org, id_of("SELECT max(id) FROM org").await);

    let hook = SaveWebhookRequest {
        format: WebhookFormat::Slack.into(),
        url: "https://hooks.example/secret".into(),
    };
    let hook = hook.encode_to_vec();
    let path = "/api/webhook";
    ann(put(), path, hook, EventKind::WebhookSaved).await;
    ann(delete(), path, none(), EventKind::WebhookRemoved).await;

    // Sites and routers.
    let add = AddSiteRequest {
        name: "Second".into(),
    };
    ann(
        post(),
        "/api/sites",
        add.encode_to_vec(),
        EventKind::SiteAdded,
    )
    .await;
    let path = |of: &str, what: &str| format!("{of}/{what}");
    let token = AddTokenRequest {
        name: "Image".into(),
        days: 30,
        max_routers: 5,
    };
    let token = token.encode_to_vec();
    ann(post(), &path(&site, "token"), token, EventKind::TokenAdded).await;
    let path_of = format!(
        "/api/tokens/{}",
        id_of("SELECT id FROM enrollment_token").await
    );
    ann(delete(), &path_of, none(), EventKind::TokenRemoved).await;
    for (method, what, kind) in [
        (post(), "token", EventKind::TokenAdded),
        (delete(), "auto-update", EventKind::AutoUpdateOff),
        (put(), "auto-update", EventKind::AutoUpdateOn),
        (put(), "rolling-updates", EventKind::RollingUpdatesOn),
        (delete(), "rolling-updates", EventKind::RollingUpdatesOff),
    ] {
        ann(method, &path(&site, what), none(), kind).await;
    }
    ann(
        post(),
        &path(&device, "approve"),
        none(),
        EventKind::Approved,
    )
    .await;
    let import = server
        .send(Method::GET, &path(&device, "import"), &boss, ours, ())
        .await;
    let import: openwrt_mgmt_proto::portal::Import = decode(import).await;
    let import = ImportRequest {
        keys: vec![import.items[0].key.clone()],
    };
    let import = import.encode_to_vec();
    ann(
        post(),
        &path(&device, "import"),
        import,
        EventKind::Imported,
    )
    .await;
    let settings = SaveSiteRequest {
        name: "Home".into(),
        settings: Some(SiteSettings {
            country: "DE".into(),
            wifi: vec![openwrt_mgmt_proto::settings::Wifi {
                ssid: "Secret Wi-Fi".into(),
                password: "secret password".into(),
                security: openwrt_mgmt_proto::settings::Security::Wpa2.into(),
                bands: vec![openwrt_mgmt_proto::settings::Band::Band5g.into()],
                ..Default::default()
            }],
            ..Default::default()
        }),
        version: 1,
    };
    ann(put(), &site, settings.encode_to_vec(), EventKind::SiteSaved).await;
    let second = id_of("SELECT id FROM site WHERE name = 'Second'").await;
    let copy = CopySettingsRequest { from: site_id }.encode_to_vec();
    let path_of = format!("/api/sites/{second}/copy");
    ann(post(), &path_of, copy, EventKind::SettingsCopied).await;
    let copy = CopySettingsRequest { from: second }.encode_to_vec();
    let path_of = path(&site, "copy");
    ann(post(), &path_of, copy, EventKind::SettingsCopied).await;
    let add = AddBlueprintRequest {
        name: "Shared".into(),
        from_site: site_id,
    };
    ann(
        post(),
        "/api/blueprints",
        add.encode_to_vec(),
        EventKind::BlueprintAdded,
    )
    .await;
    let shared = id_of("SELECT id FROM blueprint").await;
    let of_site = path(&site, "blueprint");
    ann(delete(), &of_site, none(), EventKind::BlueprintLeft).await;
    let join = JoinBlueprintRequest { blueprint: shared }.encode_to_vec();
    ann(put(), &of_site, join, EventKind::BlueprintJoined).await;
    let detail = server.send(Method::GET, &site, &boss, ours, ()).await;
    let detail: openwrt_mgmt_proto::portal::SiteDetail = decode(detail).await;
    let follow = FollowRequest {
        items: vec![detail.inherited[0].item],
    };
    let follow = follow.encode_to_vec();
    ann(post(), &of_site, follow, EventKind::BlueprintFollowed).await;
    let blueprint = format!("/api/blueprints/{shared}");
    let connected = DeviceSettings {
        tailscale: Some(openwrt_mgmt_proto::v1::Tailscale {
            advertise_routes: vec!["10.1.0.0/24".into()],
            accept_routes: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    ann(
        put(),
        &path(&device, "settings"),
        connected.encode_to_vec(),
        EventKind::SettingsSaved,
    )
    .await;
    let leave = ConnectSitesRequest {
        sites: vec![connect_sites_request::Site {
            id: site_id,
            networks: Vec::new(),
        }],
        ..Default::default()
    };
    ann(
        put(),
        "/api/connections",
        leave.encode_to_vec(),
        EventKind::SettingsSaved,
    )
    .await;
    let settings = DeviceSettings {
        own_networks: vec![openwrt_mgmt_proto::settings::OwnNetwork {
            network: 0,
            interface: "lan".into(),
        }],
        ..Default::default()
    };
    let settings = settings.encode_to_vec();
    ann(
        put(),
        &path(&device, "settings"),
        settings,
        EventKind::SettingsSaved,
    )
    .await;

    let preview = path(&site, "preview");
    let preview = server.send(Method::GET, &preview, &boss, ours, ()).await;
    let preview: Preview = decode(preview).await;
    let item = Item {
        device_id,
        digest: preview.changes[0].digest.clone(),
        overwrite: false,
    };
    assert_eq!(preview.changes[0].problem, "");
    let window = Window {
        days: vec![1, 7],
        start: 120,
        minutes: 60,
        zone: "Europe/Zurich".into(),
    };
    let path_of = path(&site, "window");
    let save = window.encode_to_vec();
    ann(put(), &path_of, save, EventKind::WindowSaved).await;
    let overview = server.send(Method::GET, "/api/overview", &boss, ours, ());
    let overview: Overview = decode(overview.await).await;
    let home = overview.sites.iter().find(|s| s.id == site_id).unwrap();
    assert_eq!(home.window, Some(window));
    assert!(home.window_opens.is_some());
    let later = ApplyRequest {
        items: vec![item.clone()],
        in_window: true,
        ..Default::default()
    };
    let later = later.encode_to_vec();
    ann(post(), "/api/apply", later, EventKind::ConfigPlanned).await;
    let remove = server.send(Method::DELETE, &path_of, &boss, ours, ()).await;
    assert_eq!(remove.status(), StatusCode::BAD_REQUEST, "it waits for it");
    let start = path(&device, "revisions/1/start");
    ann(post(), &start, none(), EventKind::ConfigStarted).await;
    let again = server.send(Method::POST, &start, &boss, ours, ()).await;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
    ann(delete(), &path_of, none(), EventKind::WindowRemoved).await;
    // As if it never was.
    sqlx::raw_sql("DELETE FROM revision; DELETE FROM rollout")
        .execute(&db)
        .await
        .unwrap();
    let apply = ApplyRequest {
        items: vec![item],
        ..Default::default()
    };
    for (starts_at, in_window) in [(None, true), (Some(1), false), (Some(i64::MAX), false)] {
        let wrong = ApplyRequest {
            starts_at,
            in_window,
            ..apply.clone()
        };
        let wrong = server.send(Method::POST, "/api/apply", &boss, ours, wrong);
        assert_eq!(wrong.await.status(), StatusCode::BAD_REQUEST);
    }
    ann(
        post(),
        "/api/apply",
        apply.encode_to_vec(),
        EventKind::ConfigApplied,
    )
    .await;
    ann(
        post(),
        &path(&device, "cancel"),
        none(),
        EventKind::ConfigCancelled,
    )
    .await;
    // As if it worked on this router, and others waited.
    let open = "INSERT INTO rollout (id, org_id, held, undo_minutes, works_since)
        SELECT rollout, org_id, true, 5, now() FROM revision";
    sqlx::query(open).execute(&db).await.unwrap();
    for (what, kind) in [
        ("continue", EventKind::ConfigContinued),
        ("keep", EventKind::ConfigKept),
        ("undo", EventKind::ConfigUndone),
    ] {
        let held = "UPDATE rollout SET held = true";
        sqlx::query(held).execute(&db).await.unwrap();
        let path = path(&device, &format!("revisions/1/{what}"));
        ann(post(), &path, none(), kind).await;
    }
    let restore = RestoreRequest::default().encode_to_vec();
    let path_of = path(&device, "revisions/1/restore");
    ann(post(), &path_of, restore, EventKind::ConfigApplied).await;
    ann(
        post(),
        &path(&device, "update"),
        none(),
        EventKind::UpdateRequested,
    )
    .await;
    let switch = |address: &str| {
        let switch = openwrt_mgmt_proto::portal::SaveSwitchRequest {
            address: address.into(),
            password: "secret".into(),
        };
        switch.encode_to_vec()
    };
    let switches = path(&device, "switches");
    let first = switch("10.0.0.2");
    ann(post(), &switches, first, EventKind::SwitchAdded).await;
    let one = format!("{switches}/1");
    let moved = switch("10.0.0.3");
    ann(put(), &one, moved, EventKind::SwitchSaved).await;
    ann(delete(), &one, none(), EventKind::SwitchRemoved).await;
    // There and back.
    let second = id_of("SELECT id FROM site WHERE name = 'Second'").await;
    let queued = "UPDATE revision SET state = 'cancelled' WHERE state = 'queued'";
    sqlx::query(queued).execute(&db).await.unwrap();
    let decided = "UPDATE rollout SET undo_at = NULL, undone_by = NULL";
    sqlx::query(decided).execute(&db).await.unwrap();
    for to in [second, site_id] {
        let path = path(&device, &format!("move/{to}"));
        ann(post(), &path, none(), EventKind::Moved).await;
    }
    let save = SaveSiteRequest {
        name: "Other".into(),
        ..Default::default()
    };
    ann(
        put(),
        &blueprint,
        save.encode_to_vec(),
        EventKind::BlueprintSaved,
    )
    .await;
    ann(delete(), &blueprint, none(), EventKind::BlueprintRemoved).await;
    ann(delete(), &device, none(), EventKind::Removed).await;
    ann(delete(), &site, none(), EventKind::SiteRemoved).await;

    // They are still there, for the org only, and without any secrets.
    let events = server
        .send(Method::GET, "/api/events", &boss, ours, ())
        .await;
    let events: Events = decode(events).await;
    assert_eq!(events.events[1].kind(), EventKind::Removed);
    assert_eq!(events.events[1].name, "router");
    assert!(!format!("{events:?}").to_lowercase().contains("secret"));

    // Nothing is missing above. The others need the router, and reading its log changes nothing.
    let things = things(&site, &device).into_iter();
    for (method, path) in things.chain(blueprint_things(&blueprint)) {
        let tried = method == Method::GET
            || [
                "scan",
                "channels",
                "restart",
                "disconnect",
                "log",
                "openwrt",
                "install",
                "replace/1",
                "move/1",
            ]
            .iter()
            .any(|a| path.ends_with(&format!("/{a}")));
        assert!(
            tried || used.borrow().contains(&(method, path.clone())),
            "{path}"
        );
    }

    // Only admins see who has access.
    let viewer = SaveMemberRequest {
        email: "bob@example.com".into(),
        role: Role::Viewer.into(),
        ..Default::default()
    };
    let viewer = viewer.encode_to_vec();
    ann(put(), "/api/members", viewer, EventKind::MemberSaved).await;
    let bob = server.log_in_as("bob@example.com", "3").await.unwrap();
    let seen = server
        .send(Method::GET, "/api/events", &bob, ours, ())
        .await;
    let seen: Events = decode(seen).await;
    assert!(seen.events.len() > 10 && !format!("{seen:?}").contains("ann@"));
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn sites_follow_their_blueprint(db: PgPool) {
    use openwrt_mgmt_proto::portal::{
        AddBlueprintRequest, ApplyRequest, Blueprint, BlueprintDetail, JoinBlueprintRequest,
        Preview, SaveSiteRequest, SiteDetail, apply_request::Item,
    };
    use openwrt_mgmt_proto::settings::{Band, Security, SiteSettings, Wifi};
    use openwrt_mgmt_proto::v1::{Option as UciOption, Report, Section, option::Value};

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.session(&boss).await.orgs[0].id;
    let band = UciOption {
        name: "band".into(),
        value: Some(Value::Scalar("5g".into())),
        ..Default::default()
    };
    let radio = Section {
        r#type: "wifi-device".into(),
        name: "radio0".into(),
        options: vec![band],
        ..Default::default()
    };
    let inventory = Report {
        radios: vec![radio],
        lan_device: "br-lan".into(),
        ..Default::default()
    };
    let routers = "WITH home AS (INSERT INTO site (org_id, name)
             VALUES ($1, 'A'), ($1, 'B') RETURNING id, org_id, name)
         INSERT INTO device (org_id, site_id, public_key, protocol_version, hostname, approved,
             inventory) SELECT org_id, id, sha256(id::text::bytea), 5, name, true, $2 FROM home";
    let routers = sqlx::query(routers).bind(org);
    let routers = routers.bind(inventory.encode_to_vec());
    routers.execute(&db).await.unwrap();
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM site ORDER BY name")
        .fetch_all(&db)
        .await
        .unwrap();
    let [a, b] = [ids[0], ids[1]].map(|id| format!("/api/sites/{id}"));
    let put = async |path: &str, name: &str, version: u64, passwords: &[(&str, &str)]| {
        let old = server.send(Method::GET, path, &boss, org, ()).await;
        let old: SiteDetail = match path.contains("blueprints") {
            true => decode::<BlueprintDetail>(old).await.detail.unwrap(),
            false => decode(old).await,
        };
        let known = old.settings.unwrap().wifi;
        let wifi = passwords.iter().map(|(ssid, password)| Wifi {
            id: known.iter().find(|w| w.ssid == *ssid).map_or(0, |w| w.id),
            ssid: ssid.to_string(),
            password: password.to_string(),
            security: Security::Wpa2.into(),
            bands: vec![Band::Band5g.into()],
            ..Default::default()
        });
        let request = SaveSiteRequest {
            name: name.into(),
            version,
            settings: Some(SiteSettings {
                wifi: wifi.collect(),
                ..Default::default()
            }),
        };
        let saved = server.send(Method::PUT, path, &boss, org, request).await;
        saved.status()
    };
    let digests = async |path: &str| -> Vec<Item> {
        let preview = format!("{path}/preview");
        let preview = server.send(Method::GET, &preview, &boss, org, ()).await;
        let preview: Preview = decode(preview).await;
        let items = preview.changes.into_iter().map(|c| Item {
            device_id: c.device_id,
            digest: c.digest,
            overwrite: false,
        });
        items.collect()
    };
    let old = [("Home", "the old password")];
    assert_eq!(put(&a, "A", 0, &old).await, StatusCode::NO_CONTENT);
    assert_eq!(put(&b, "B", 0, &old).await, StatusCode::NO_CONTENT);
    let before = (digests(&a).await, digests(&b).await);

    // Neither of these changes a router.
    let add = AddBlueprintRequest {
        name: "Shared".into(),
        from_site: ids[0],
    };
    let add = server.send(Method::POST, "/api/blueprints", &boss, org, add);
    let shared: Blueprint = decode(add.await).await;
    let join = JoinBlueprintRequest {
        blueprint: shared.id,
    };
    let path = format!("{b}/blueprint");
    let join = server.send(Method::PUT, &path, &boss, org, join).await;
    assert_eq!(join.status(), StatusCode::NO_CONTENT);
    assert_eq!((digests(&a).await, digests(&b).await), before);

    // One password for both, on all routers at once.
    let shared = format!("/api/blueprints/{}", shared.id);
    let new = [("Home", "the new password"), ("Guests", "come on in!")];
    let version = 0;
    let saved = put(&shared, "Shared", version, &new).await;
    assert_eq!(saved, StatusCode::NO_CONTENT);
    let again = put(&shared, "Shared", version, &new).await;
    assert_eq!(again, StatusCode::BAD_REQUEST);
    // Nor can someone overwrite it who had a site open.
    assert_eq!(put(&b, "B", 2, &old).await, StatusCode::BAD_REQUEST);
    let items = digests(&shared).await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], digests(&a).await[0]);
    assert!(items[0] != before.0[0] && items[1] != before.1[0]);
    let apply = ApplyRequest {
        items,
        ..Default::default()
    };
    let apply = server.send(Method::POST, "/api/apply", &boss, org, apply);
    assert_eq!(apply.await.status(), StatusCode::NO_CONTENT);
    let first = "SELECT count(DISTINCT rollout) * 10 + count(*) FILTER (WHERE first) FROM revision";
    let first: i64 = sqlx::query_scalar(first).fetch_one(&db).await.unwrap();
    assert_eq!(first, 11);

    // Without the blueprint, everything stays as it is.
    let has = "SELECT string_agg(settings::text, '' ORDER BY id) FROM site";
    let had: String = sqlx::query_scalar(has).fetch_one(&db).await.unwrap();
    let removed = server.send(Method::DELETE, &shared, &boss, org, ()).await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let has: String = sqlx::query_scalar(has).fetch_one(&db).await.unwrap();
    assert_eq!(has, had);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn api_keys_do_what_they_may(db: PgPool) {
    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.session(&boss).await.orgs[0].id;
    let other = server.add_org("Other").await;
    let create = async |role: Role| -> String {
        use openwrt_mgmt_proto::portal::{CreateApiKeyRequest, CreatedApiKey};
        let request = CreateApiKeyRequest {
            name: "script".into(),
            role: role.into(),
            expires_in_days: 1,
        };
        let created = server
            .send(Method::POST, "/api/keys", &boss, org, request)
            .await;
        decode::<CreatedApiKey>(created).await.key
    };
    let editor = create(Role::Editor).await;
    let viewer = create(Role::Viewer).await;

    // Without an Origin, which only browsers send, and without naming the org.
    let site = json!({ "name": "Zürich" });
    let (status, added) = server
        .program(&editor, Method::POST, "/api/sites", site.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let added: Value = serde_json::from_str(&added).unwrap();
    let (status, why) = server
        .program(&editor, Method::POST, "/api/sites", site.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(why, "There is a site with this name already");
    // Everything for an image of routers that join by themselves.
    let path = format!("/api/sites/{}/token", added["id"].as_str().unwrap());
    let nameless = json!({ "days": 30 });
    let (status, _) = server.program(&editor, Method::POST, &path, nameless).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let image = json!({ "name": "Image", "days": 30, "maxRouters": 20 });
    let (_, token) = server.program(&editor, Method::POST, &path, image).await;
    let token: Value = serde_json::from_str(&token).unwrap();
    let line = format!("option token '{}'", token["token"].as_str().unwrap());
    let config = token["config"].as_str().unwrap();
    assert!(config.contains(&line) && config.contains("option enabled '1'"));
    let (_, tokens) = server
        .program(&viewer, Method::GET, "/api/tokens", json!(null))
        .await;
    assert!(!tokens.contains(token["token"].as_str().unwrap()));
    let tokens: Value = serde_json::from_str(&tokens).unwrap();
    assert_eq!(tokens["tokens"][0]["maxRouters"], 20);
    let (_, overview) = server
        .program(&viewer, Method::GET, "/api/overview", json!(null))
        .await;
    let overview: Value = serde_json::from_str(&overview).unwrap();
    assert_eq!(overview["sites"][0]["name"], "Zürich");
    assert_eq!(overview["devices"], json!([]));
    let denied = server
        .program(&viewer, Method::POST, "/api/sites", site.clone())
        .await;
    assert_eq!(denied.0, StatusCode::FORBIDDEN);
    let typo = json!({ "nmae": "x" });
    let (status, why) = server
        .program(&editor, Method::POST, "/api/sites", typo)
        .await;
    assert!(
        status == StatusCode::BAD_REQUEST && why.contains("nmae"),
        "{why}"
    );

    // As Prometheus asks for them.
    let metrics = Request::get("/api/metrics")
        .header(header::AUTHORIZATION, format!("Bearer {viewer}"))
        .header(
            header::ACCEPT,
            "application/openmetrics-text;version=1.0.0;q=0.6,text/plain;version=0.0.4;q=0.5,*/*;q=0.1",
        )
        .body(Body::empty());
    let metrics = server.request(metrics.unwrap()).await;
    assert_eq!(metrics.status(), StatusCode::OK);
    let kind = metrics.headers()[header::CONTENT_TYPE].to_str().unwrap();
    assert!(kind.starts_with("text/plain"), "{kind}");
    let stranger = Request::get("/api/metrics").body(Body::empty()).unwrap();
    let stranger = server.request(stranger).await;
    assert_eq!(stranger.status(), StatusCode::UNAUTHORIZED);

    // A leaked key cannot get itself more access, or reach another org.
    let member = json!({ "email": "eve@example.com", "role": "ROLE_ADMIN" });
    let key = json!({ "name": "more", "role": "ROLE_EDITOR" });
    for (method, path, body) in [
        (Method::GET, "/api/members", json!(null)),
        (Method::PUT, "/api/members", member),
        (Method::GET, "/api/keys", json!(null)),
        (Method::POST, "/api/keys", key),
        (Method::GET, "/api/webhook", json!(null)),
        (Method::PUT, "/api/webhook", json!(null)),
        (Method::DELETE, "/api/webhook", json!(null)),
        (Method::POST, "/api/webhook/test", json!(null)),
        (Method::POST, "/api/orgs", site.clone()),
    ] {
        let (status, _) = server.program(&editor, method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let elsewhere = Request::get("/api/overview")
        .header(header::AUTHORIZATION, format!("Bearer {editor}"))
        .header("Org", other)
        .body(Body::empty());
    let elsewhere = server.request(elsewhere.unwrap()).await;
    assert_eq!(elsewhere.status(), StatusCode::FORBIDDEN);

    // A wrong key is not saved by a good cookie. It could come from another website.
    let mixed = Request::post("/api/sites")
        .header(header::AUTHORIZATION, "Bearer wrong")
        .header(header::COOKIE, &boss)
        .body(Body::empty());
    let mixed = server.request(mixed.unwrap()).await;
    assert_eq!(mixed.status(), StatusCode::UNAUTHORIZED);

    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM api_key WHERE sha256 = $1")
        .bind(editor.as_bytes())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored, 0);
    sqlx::query("UPDATE api_key SET expires_at = now()")
        .execute(&db)
        .await
        .unwrap();
    let expired = server
        .program(&editor, Method::GET, "/api/overview", json!(null))
        .await;
    assert_eq!(expired.0, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn keys_go_with_who_created_them(db: PgPool) {
    use openwrt_mgmt_proto::portal::{
        ApiKeys, CreateApiKeyRequest, CreatedApiKey, RemoveMemberRequest,
    };
    let server = Server::start(db, false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let ours = server.add_org("Ours").await;
    let other = server.add_org("Other").await;
    for org in [ours, other] {
        server
            .invite(&boss, org, "ann@example.com", Role::Admin)
            .await;
    }
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let create = async |who: &str, org: i64, name: &str| -> String {
        let request = CreateApiKeyRequest {
            name: name.into(),
            role: Role::Viewer.into(),
            expires_in_days: 1,
        };
        let created = server.send(Method::POST, "/api/keys", who, org, request);
        decode::<CreatedApiKey>(created.await).await.key
    };
    let works = async |key: &str| {
        let overview = server.program(key, Method::GET, "/api/overview", json!(null));
        overview.await.0 == StatusCode::OK
    };
    let hers = create(&ann, ours, "hers").await;
    let elsewhere = create(&ann, other, "elsewhere").await;
    let kept = create(&boss, ours, "kept").await;

    let keys = server.send(Method::GET, "/api/keys", &boss, ours, ()).await;
    let keys = decode::<ApiKeys>(keys).await.keys;
    let members = server.send(Method::GET, "/api/members", &boss, ours, ());
    let members = decode::<Members>(members.await).await.members;
    assert_eq!(members.len(), 1);
    assert_eq!(keys[0].member, Some(members[0].id));
    // Not a member, but in charge of the server.
    assert_eq!(keys[1].member, None);

    let path = format!("/api/members/{}", members[0].id);
    let request = RemoveMemberRequest { remove_keys: true };
    let removed = server.send(Method::DELETE, &path, &boss, ours, request);
    assert_eq!(removed.await.status(), StatusCode::NO_CONTENT);
    assert!(!works(&hers).await);
    assert!(works(&kept).await);
    // That org has not asked for it.
    assert!(works(&elsewhere).await);
    let events = server.send(Method::GET, "/api/events", &boss, ours, ());
    let events: Events = decode(events.await).await;
    assert_eq!(events.events[0].kind(), EventKind::KeyRemoved);
    assert_eq!(events.events[0].detail, "hers");

    // Without asking for it, they stay.
    let path = format!("/api/members/{}", members[0].id);
    let removed = server.send(Method::DELETE, &path, &boss, other, ());
    assert_eq!(removed.await.status(), StatusCode::NO_CONTENT);
    assert!(works(&elsewhere).await);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn logs_out_everywhere(db: PgPool) {
    use openwrt_mgmt_proto::portal::LogoutRequest;
    let server = Server::start(db, false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.session(&boss).await.orgs[0].id;
    server
        .invite(&boss, org, "ann@example.com", Role::Viewer)
        .await;
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let mut sessions = Vec::new();
    for _ in 0..3 {
        sessions.push(server.log_in_as(BOSS, "1").await.unwrap());
    }
    let is_in = async |who: &str| !server.session(who).await.user.is_empty();
    let log_out = async |who: &str, everywhere| {
        let request = LogoutRequest { everywhere };
        let done = server.send(Method::POST, "/api/logout", who, org, request);
        assert_eq!(done.await.status(), StatusCode::NO_CONTENT);
    };
    log_out(&sessions[0], false).await;
    assert!(!is_in(&sessions[0]).await && is_in(&sessions[1]).await);
    // Someone who is out already cannot do it, nor someone who never was in.
    log_out(&sessions[0], true).await;
    log_out("__Host-session=made-up", true).await;
    assert!(is_in(&sessions[1]).await);
    log_out(&sessions[1], true).await;
    assert!(!is_in(&sessions[1]).await && !is_in(&sessions[2]).await && !is_in(&boss).await);
    assert!(is_in(&ann).await);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn webhooks_belong_to_an_org_and_stay_secret(db: PgPool) {
    use openwrt_mgmt_proto::portal::{SaveWebhookRequest, SavedWebhook, Webhook};
    use openwrt_mgmt_proto::settings::WebhookFormat;

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let (ours, theirs) = (server.add_org("Ours").await, server.add_org("Theirs").await);
    let path = "/api/webhook";
    let save = async |format: WebhookFormat, url: &str| {
        let request = SaveWebhookRequest {
            format: format.into(),
            url: url.into(),
        };
        server.send(Method::PUT, path, &boss, ours, request).await
    };
    let show = async |org| {
        let shown = server.send(Method::GET, path, &boss, org, ()).await;
        shown.into_body().collect().await.unwrap().to_bytes()
    };
    let test = async |org| {
        let test = server.send(Method::POST, "/api/webhook/test", &boss, org, ());
        let test = test.await;
        let status = test.status();
        let why = test.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(why.to_vec()).unwrap())
    };
    let bad = StatusCode::BAD_REQUEST;
    for url in ["http://hooks.example/", "https://me@hooks.example/", ""] {
        assert_eq!(save(WebhookFormat::Ntfy, url).await.status(), bad, "{url}");
    }
    let url = "https://localhost:5432/hidden-token";
    assert_eq!(save(WebhookFormat::Unspecified, url).await.status(), bad);
    assert_eq!(test(ours).await.1, "Set up notifications first");

    let saved: SavedWebhook = decode(save(WebhookFormat::Json, url).await).await;
    assert_eq!(saved.secret.len(), 64);
    let shown = show(ours).await;
    let hook = Webhook::decode(shown.clone()).unwrap();
    assert_eq!(hook.format(), WebhookFormat::Json);
    assert!(!String::from_utf8_lossy(&shown).contains("hidden"));
    let sealed = "SELECT sealed FROM webhook";
    let sealed: Vec<u8> = sqlx::query_scalar(sealed).fetch_one(&db).await.unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("hidden"));
    // Not into the network of the server, and without a word about what is there.
    let own = test(ours).await;
    save(WebhookFormat::Json, "https://name.invalid/").await;
    let none = test(ours).await;
    assert_eq!((own.0, &own), (bad, &none));

    assert_eq!(show(theirs).await.len(), 0);
    let remove = server.send(Method::DELETE, path, &boss, theirs, ()).await;
    assert_eq!(remove.status(), StatusCode::NO_CONTENT);
    assert_ne!(show(ours).await.len(), 0);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn invitations_belong_to_an_address(db: PgPool) {
    let server = Server::start(db, true).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Victor Victim").await;
    let invite = async |email| server.invite(&boss, org, email, Role::Admin).await;
    let orgs = async |who: &str| -> Vec<String> {
        let session = server.session(who).await;
        session.orgs.into_iter().map(|o| o.name).collect()
    };

    // Nobody lands in a stranger's org that looks like their own.
    invite("victim@example.com").await;
    let victim = server.log_in_as("victim@example.com", "2").await.unwrap();
    assert_eq!(orgs(&victim).await, ["Someone"]);
    let invitation = server.session(&victim).await.invitations.remove(0);
    assert_eq!(invitation.org, "Victor Victim");
    // Nor does the inviting org learn anything about them.
    let members = server
        .send(Method::GET, "/api/members", &boss, org, ())
        .await;
    let members: Members = decode(members).await;
    assert_eq!((members.members.len(), members.invitations.len()), (0, 1));
    let path = format!("/api/session/invitations/{}", invitation.id);
    server.send(Method::POST, &path, &victim, 0, ()).await;
    assert_eq!(orgs(&victim).await, ["Someone", "Victor Victim"]);

    // The former owner of an address gets nothing that is meant for the new one.
    let former = server.log_in_as("ann@example.com", "3").await.unwrap();
    invite("ann@example.com").await;
    assert!(server.session(&former).await.invitations.is_empty());
    let new = server.log_in_as("ann@example.com", "4").await.unwrap();
    assert_eq!(server.session(&new).await.invitations.len(), 1);
    assert!(server.session(&former).await.invitations.is_empty());
    assert_eq!(orgs(&former).await, ["Someone"]);

    // Admins of the server always get in, with a new Google account as well.
    // The old one is not an admin anymore.
    invite(BOSS).await;
    let again = server.log_in_as(BOSS, "5").await.unwrap();
    assert!(server.session(&again).await.operator);
    assert!(!server.session(&boss).await.operator);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_new_password_ends_sessions(db: PgPool) {
    let start = |password: &str| {
        let config = Config {
            public_url: ORIGIN.into(),
            admin_password: Some(password.into()),
            ..Default::default()
        };
        let router = router(App::new(db.clone(), config).unwrap());
        Server {
            router,
            google: FakeGoogle::default(),
            db: db.clone(),
        }
    };
    let old = start("correct horse battery");
    let login = openwrt_mgmt_proto::portal::LoginRequest {
        password: "correct horse battery".into(),
    };
    let login = old.send(Method::POST, "/api/login", "", 0, login).await;
    let session = format!("__Host-session={}", cookies(&login)["__Host-session"]);
    assert_eq!(old.session(&session).await.user, "admin");
    let same = start("correct horse battery");
    assert_eq!(same.session(&session).await.user, "admin");
    let new = start("staple correct horse");
    assert_eq!(new.session(&session).await.user, "");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn every_file_of_the_portal_is_served(db: PgPool) {
    let server = Server::start(db, false).await;
    let files = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/dist")).unwrap();
    let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
    for name in names.filter(|n| !n.ends_with(".gz") && n != "index.html") {
        let request = Request::get(format!("/{name}")).body(Body::empty());
        let response = server.request(request.unwrap()).await;
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        assert!(response.headers().contains_key("portal-build"));
    }
}

/// Stands in for a provider such as Authentik, which wants its login as the
/// specification says, and only tells the address when asked for it.
async fn start_provider(db: PgPool, trust_emails: bool) -> (Server, String) {
    async fn token(headers: header::HeaderMap, state: State<FakeGoogle>) -> Json<Value> {
        // client:se+cret
        let basic = "Basic Y2xpZW50OnNlJTJCY3JldA==";
        assert_eq!(headers[header::AUTHORIZATION], basic);
        let (mut claims, _) = state.0.0.lock().unwrap().clone().unwrap();
        for hidden in ["email", "email_verified", "name"] {
            claims.as_object_mut().unwrap().remove(hidden);
        }
        claims["aud"] = json!(["client"]);
        let payload = BASE64.encode(claims.to_string());
        let id_token = format!("header.{payload}.signature");
        Json(json!({ "id_token": id_token, "access_token": "access" }))
    }
    async fn userinfo(headers: header::HeaderMap, state: State<FakeGoogle>) -> Json<Value> {
        assert_eq!(headers[header::AUTHORIZATION], "Bearer access");
        let (claims, _) = state.0.0.lock().unwrap().take().unwrap();
        let sub = claims.get("other_sub").unwrap_or(&claims["sub"]);
        Json(json!({
            "sub": sub,
            "email": claims["email"],
            "email_verified": claims["email_verified"],
        }))
    }
    let google = FakeGoogle::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let issuer = format!("{base}/app/");
    let about = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{base}/authorize?kind=code"),
        "token_endpoint": format!("{base}/token"),
        "userinfo_endpoint": format!("{base}/userinfo"),
    });
    let fake = Router::new()
        .route(
            "/app/.well-known/openid-configuration",
            get(|| async { Json(about) }),
        )
        .route("/token", post(token))
        .route("/userinfo", get(userinfo))
        .with_state(google.clone());
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });
    let new = |issuer: &str| Provider::new(issuer.into(), "client".into(), "se+cret".into());
    assert!(new("http://sso.example/").is_err());
    let mut provider = new("https://sso.example/").unwrap();
    assert_eq!(provider.name, "sso.example");
    // Without the slash, as people do.
    provider.issuer = format!("{base}/app");
    provider.trust_emails = trust_emails;
    let config = Config {
        public_url: ORIGIN.into(),
        provider: Some(provider),
        admin_emails: vec![BOSS.into()],
        ..Default::default()
    };
    let router = router(App::new(db.clone(), config).unwrap());
    (Server { router, google, db }, issuer)
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn any_provider_can_say_who_someone_is(db: PgPool) {
    let google = Server::start(db.clone(), false).await;
    let boss = google.log_in_as(BOSS, "1").await.unwrap();
    let org = google.session(&boss).await.orgs[0].id;
    google
        .invite(&boss, org, "ann@example.com", Role::Admin)
        .await;
    let ann = google.log_in_as("ann@example.com", "2").await.unwrap();

    let (server, issuer) = start_provider(db.clone(), false).await;
    let log_in = async |email: &str, id: &str, change: fn(&mut Value)| {
        let iss = issuer.clone();
        let logged_in = server.log_in(|claims| {
            claims["iss"] = iss.into();
            claims["email"] = email.into();
            claims["sub"] = id.into();
            change(claims);
        });
        logged_in.await
    };
    // Whom Google vouched for has to log in again.
    assert_eq!(server.session(&ann).await.user, "");
    let session = server.session("").await;
    assert_eq!(session.provider, "sso.example");

    let failed = || Err("failed".to_string());
    let tampered: [fn(&mut Value); 4] = [
        |c| c["iss"] = "https://accounts.google.com".into(),
        |c| c["email_verified"] = false.into(),
        |c| c["email_verified"] = Value::Null,
        |c| c["other_sub"] = "7".into(),
    ];
    for change in tampered {
        assert_eq!(log_in(BOSS, "1", change).await, failed());
    }

    // The same id from someone else is another person, even with the address.
    let refused = log_in("ann@example.com", "2", |_| {}).await;
    assert_eq!(refused, Err("refused".into()));
    let boss = log_in(BOSS, "2", |c| c["email_verified"] = "true".into()).await;
    let boss = boss.unwrap();
    assert!(server.session(&boss).await.operator);
    server
        .invite(&boss, org, "bob@example.com", Role::Viewer)
        .await;
    let bob = log_in("bob@example.com", "3", |_| {}).await.unwrap();
    let orgs = server.session(&bob).await.orgs;
    assert_eq!((orgs[0].id, orgs[0].role()), (org, Role::Viewer));
    // Known by the id from now on.
    let bob = log_in("bobby@example.com", "3", |_| {}).await.unwrap();
    assert_eq!(server.session(&bob).await.orgs, orgs);

    // Those who logged in with Google are still known there.
    let ann = google.log_in_as("ann@example.com", "2").await.unwrap();
    assert_eq!(google.session(&ann).await.orgs[0].role(), Role::Admin);
    assert_eq!(google.session(&bob).await.user, "");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn addresses_count_unchecked_if_the_settings_say_so(db: PgPool) {
    let (server, issuer) = start_provider(db, true).await;
    let logged_in = server.log_in(|claims| {
        claims["iss"] = issuer.into();
        claims["email_verified"] = false.into();
    });
    assert!(logged_in.await.is_ok());
}

/// Someone could open requests before their access is taken away, and only finish them later.
#[sqlx::test(migrator = "MIGRATOR")]
async fn a_slow_request_does_not_keep_access(db: PgPool) {
    use std::io::{Read, Write};

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Ours").await;
    server
        .invite(&boss, org, "eve@example.com", Role::Admin)
        .await;
    let eve = server.log_in_as("eve@example.com", "2").await.unwrap();
    // Another one, as the last admin cannot do it anyway.
    server
        .invite(&boss, org, "ann@example.com", Role::Admin)
        .await;
    server.log_in_as("ann@example.com", "3").await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = server.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let request = SaveMemberRequest {
        email: "eve.again@example.com".into(),
        role: Role::Admin.into(),
        ..Default::default()
    };
    let body = request.encode_to_vec();
    let head = format!(
        "PUT /api/members HTTP/1.1\r\nHost: portal.example\r\nOrigin: {ORIGIN}\r\nCookie: {eve}\r\n\
         Org: {org}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut slow = std::net::TcpStream::connect(address).unwrap();
    slow.write_all(head.as_bytes()).unwrap();
    slow.write_all(&body[..1]).unwrap();
    // The server has looked at who that is by now.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let query = "SELECT id FROM account WHERE email = 'eve@example.com'";
    let id: i64 = sqlx::query_scalar(query).fetch_one(&db).await.unwrap();
    let path = format!("/api/members/{id}");
    let removed = server.send(Method::DELETE, &path, &boss, org, ()).await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    slow.write_all(&body[1..]).unwrap();
    let answer = tokio::task::spawn_blocking(move || {
        let mut answer = String::new();
        slow.read_to_string(&mut answer).map(|_| answer)
    });
    let answer = answer.await.unwrap().unwrap();
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    let invited = "SELECT count(*) FROM invitation";
    let invited: i64 = sqlx::query_scalar(invited).fetch_one(&db).await.unwrap();
    assert_eq!(invited, 0);
}

/// The last release does not show people with access to single sites, so an admin may have
/// invited one of them again there.
#[sqlx::test(migrator = "MIGRATOR")]
async fn removed_people_do_not_come_back_with_an_invitation(db: PgPool) {
    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Ours").await;
    let site: i64 =
        sqlx::query_scalar("INSERT INTO site (org_id, name) VALUES ($1, 'A') RETURNING id")
            .bind(org)
            .fetch_one(&db)
            .await
            .unwrap();
    let limited = SaveMemberRequest {
        email: "ann@example.com".into(),
        sites: at(&[(site, Role::Viewer)]),
        ..Default::default()
    };
    server
        .send(Method::PUT, "/api/members", &boss, org, limited)
        .await;
    server.log_in_as("ann@example.com", "2").await.unwrap();
    let older =
        "INSERT INTO invitation (org_id, email, role) VALUES ($1, 'ann@example.com', 'editor')";
    sqlx::query(older).bind(org).execute(&db).await.unwrap();

    let query = "SELECT id FROM account WHERE email = 'ann@example.com'";
    let id: i64 = sqlx::query_scalar(query).fetch_one(&db).await.unwrap();
    let path = format!("/api/members/{id}");
    let removed = server.send(Method::DELETE, &path, &boss, org, ()).await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let again = server.log_in_as("ann@example.com", "2").await;
    assert_eq!(again, Err("refused".into()));
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_router_does_not_bring_its_past_along(db: PgPool) {
    use openwrt_mgmt_proto::portal::{Daily, Metrics, Outages};

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Ours").await;
    // Nothing happened for a long time before it moves.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO site (org_id, name) VALUES ({org}, 'A'), ({org}, 'B');
         INSERT INTO device (org_id, site_id, public_key, approved, hostname, enrolled_at)
             SELECT org_id, id, 'key', true, 'router', now() - interval '25 days' FROM site WHERE name = 'A';
         INSERT INTO event (org_id, site_id, device_id, name, kind, actor, detail, at)
             SELECT org_id, site_id, id, hostname, 'EVENT_KIND_APPROVED', 'ann', '', enrolled_at FROM device;
         INSERT INTO server_run (started_at) VALUES (now() - interval '25 days');
         INSERT INTO series (device_id, name, attributes, counter) SELECT id, name, attributes, false
             FROM device, (VALUES ('system.uptime', ''),
                 ('wifi.client.signal', 'wifi.client.mac=02:00:00:00:00:01')) s (name, attributes);
         INSERT INTO sample (device_id, at, series, value)
             SELECT device_id, now() - interval '3 days', ARRAY[id], ARRAY[1] FROM series
             WHERE name = 'system.uptime';
         INSERT INTO client_sample (device_id, at, series, value)
             SELECT device_id, now() - interval '3 days', ARRAY[id], ARRAY[1] FROM series
             WHERE name <> 'system.uptime';
         INSERT INTO outage (org_id, device_id, started_at, ended_at, cause)
             SELECT org_id, id, now() - interval '3 days', now() - interval '2 days', 'line' FROM device;
         INSERT INTO daily (device_id, day, received, known_secs, away_secs)
             SELECT id, current_date - 3, 1000, 86400, 3600 FROM device"
    )))
    .execute(&db)
    .await
    .unwrap();
    let (device, site): (i64, i64) =
        sqlx::query_as("SELECT device.id, site.id FROM device, site WHERE site.name = 'B'")
            .fetch_one(&db)
            .await
            .unwrap();
    let limited = SaveMemberRequest {
        email: "ann@example.com".into(),
        sites: at(&[(site, Role::Viewer)]),
        ..Default::default()
    };
    server
        .send(Method::PUT, "/api/members", &boss, org, limited)
        .await;
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let path = format!("/api/devices/{device}/move/{site}");
    let moved = server.send(Method::POST, &path, &boss, org, ()).await;
    assert_eq!(moved.status(), StatusCode::NO_CONTENT);

    let get = async |who: &str, path: String| server.send(Method::GET, &path, who, org, ()).await;
    for (who, count) in [(&boss, 1), (&ann, 0)] {
        for path in [
            format!("/api/devices/{device}/metrics/720"),
            format!("/api/sites/{site}/clients/02:00:00:00:00:01/metrics/720"),
        ] {
            let metrics: Metrics = decode(get(who, path.clone()).await).await;
            assert_eq!(metrics.series.len(), count, "{path}");
        }
        for path in [
            "/api/outages/720".to_string(),
            format!("/api/sites/{site}/outages/720"),
            format!("/api/devices/{device}/outages/720"),
        ] {
            let outages: Outages = decode(get(who, path.clone()).await).await;
            assert_eq!(outages.outages.len(), count, "{path}");
            assert_eq!(outages.availability[0].share < 1.0, count == 1, "{path}");
        }
        for path in [
            format!("/api/sites/{site}/daily"),
            format!("/api/devices/{device}/daily"),
        ] {
            let daily: Daily = decode(get(who, path.clone()).await).await;
            assert_eq!(daily.days.len(), count, "{path}");
        }
    }
}

/// Routers of other sites would wait for as long.
#[sqlx::test(migrator = "MIGRATOR")]
async fn a_window_does_not_hold_up_other_sites(db: PgPool) {
    use openwrt_mgmt_proto::portal::Window;

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Ours").await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO site (org_id, name, window_days, window_start, window_minutes, window_zone)
             VALUES ({org}, 'A', 127, 0, 60, 'UTC'), ({org}, 'B', 127, 0, 60, 'UTC');
         INSERT INTO device (org_id, site_id, public_key, approved, hostname)
             SELECT org_id, id, sha256(id::text::bytea), true, name FROM site WHERE org_id = {org};
         INSERT INTO rollout (id, org_id, held, in_window) VALUES (1, {org}, true, true);
         INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config, state)
             SELECT org_id, id, 1, 1, hostname = 'A', false, '', 'planned' FROM device"
    )))
    .execute(&db)
    .await
    .unwrap();
    let site: i64 = sqlx::query_scalar("SELECT id FROM site WHERE name = 'A'")
        .fetch_one(&db)
        .await
        .unwrap();
    let limited = SaveMemberRequest {
        email: "ann@example.com".into(),
        sites: at(&[(site, Role::Editor)]),
        ..Default::default()
    };
    server
        .send(Method::PUT, "/api/members", &boss, org, limited)
        .await;
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let path = format!("/api/sites/{site}/window");
    let save = async |who: &str| {
        let window = Window {
            days: vec![1],
            start: 0,
            minutes: 30,
            zone: "UTC".into(),
        };
        let saved = server.send(Method::PUT, &path, who, org, window).await;
        saved.status()
    };
    assert_eq!(save(&ann).await, StatusCode::FORBIDDEN);
    assert_eq!(save(&boss).await, StatusCode::NO_CONTENT);
    let done = "UPDATE revision SET state = 'applied'";
    sqlx::query(done).execute(&db).await.unwrap();
    assert_eq!(save(&ann).await, StatusCode::NO_CONTENT);
}

/// That is what connecting sites does, which is about several of them.
#[sqlx::test(migrator = "MIGRATOR")]
async fn people_with_some_sites_do_not_share_networks(db: PgPool) {
    use openwrt_mgmt_proto::portal::{DeviceDetail, RestoreRequest};
    use openwrt_mgmt_proto::settings::DeviceSettings;
    use openwrt_mgmt_proto::v1::Tailscale;

    let server = Server::start(db.clone(), false).await;
    let boss = server.log_in_as(BOSS, "1").await.unwrap();
    let org = server.add_org("Ours").await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO site (org_id, name) VALUES ({org}, 'A');
         INSERT INTO device (org_id, site_id, public_key, approved, hostname, protocol_version)
             SELECT org_id, id, 'key', true, name, 10 FROM site"
    )))
    .execute(&db)
    .await
    .unwrap();
    let (site, device): (i64, i64) = sqlx::query_as("SELECT site_id, id FROM device")
        .fetch_one(&db)
        .await
        .unwrap();
    let limited = SaveMemberRequest {
        email: "ann@example.com".into(),
        sites: at(&[(site, Role::Editor)]),
        ..Default::default()
    };
    server
        .send(Method::PUT, "/api/members", &boss, org, limited)
        .await;
    let ann = server.log_in_as("ann@example.com", "2").await.unwrap();
    let path = format!("/api/devices/{device}");
    let save = async |who: &str, tailscale: Option<Tailscale>| {
        let settings = DeviceSettings {
            tailscale,
            ..Default::default()
        };
        let path = format!("{path}/settings");
        let saved = server.send(Method::PUT, &path, who, org, settings).await;
        saved.status()
    };
    let (ok, forbidden) = (StatusCode::NO_CONTENT, StatusCode::FORBIDDEN);
    let alone = Tailscale::default();
    let offers = Tailscale {
        advertise_routes: vec!["192.168.1.0/24".into(), "192.168.2.0/24".into()],
        ..alone.clone()
    };
    let accepts = Tailscale {
        accept_routes: true,
        ..alone.clone()
    };
    // Tailscale itself is theirs.
    assert_eq!(save(&ann, Some(offers.clone())).await, forbidden);
    assert_eq!(save(&ann, Some(accepts.clone())).await, forbidden);
    assert_eq!(save(&ann, Some(alone.clone())).await, ok);
    assert_eq!(save(&ann, None).await, ok);

    let both = Tailscale {
        accept_routes: true,
        ..offers.clone()
    };
    assert_eq!(save(&boss, Some(both.clone())).await, ok);
    for change in [None, Some(alone), Some(offers), Some(accepts)] {
        assert_eq!(save(&ann, change).await, forbidden);
    }
    // What they see can be saved with other changes, in any order.
    let detail: DeviceDetail = decode(server.send(Method::GET, &path, &ann, org, ()).await).await;
    let mut seen = detail.settings.unwrap().tailscale.unwrap();
    seen.hostname = "another".into();
    seen.advertise_routes.reverse();
    assert_eq!(save(&ann, Some(seen)).await, ok);

    // Nor do they get there with an older config.
    let vault = ring::aead::LessSafeKey::new(
        ring::aead::UnboundKey::new(&ring::aead::CHACHA20_POLY1305, &[0x5a; 32]).unwrap(),
    );
    for (number, tailscale) in [(1, Some(both)), (2, None)] {
        let config = openwrt_mgmt_proto::v1::Apply {
            tailscale,
            ..Default::default()
        };
        let mut sealed = config.encode_to_vec();
        let nonce = ring::aead::Nonce::assume_unique_for_key([number; 12]);
        let place = format!("revision {device} {number}");
        vault
            .seal_in_place_append_tag(nonce, ring::aead::Aad::from(place), &mut sealed)
            .unwrap();
        let sealed = [vec![number; 12], sealed].concat();
        let add = "INSERT INTO revision
             (org_id, device_id, number, rollout, first, overwrite, config, state)
             VALUES ($1, $2, $3, $3, true, false, $4, 'applied')";
        let add = sqlx::query(add).bind(org).bind(device);
        let add = add.bind(i64::from(number)).bind(sealed);
        add.execute(&db).await.unwrap();
    }
    let restore = async |who: &str, number: i64| {
        let path = format!("{path}/revisions/{number}/restore");
        let request = RestoreRequest::default();
        let restored = server.send(Method::POST, &path, who, org, request).await;
        restored.status()
    };
    assert_eq!(restore(&ann, 1).await, forbidden);
    assert_eq!(restore(&ann, 2).await, ok);
    assert_eq!(restore(&boss, 1).await, ok);
}
