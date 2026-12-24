//! Who gets in, and that orgs cannot reach each other.
//! Needs Postgres: set DATABASE_URL to a role that may create databases.

use axum::body::Body;
use axum::extract::{Form, State};
use axum::http::{Method, Request, Response, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD as BASE64;
use http_body_util::BodyExt;
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{Members, Overview, Role, SaveMemberRequest, Session};
use openwrt_mgmt_server::{App, Config, Google, MIGRATOR, router};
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
        let config = Config {
            public_url: ORIGIN.into(),
            admin_password: Some("correct horse battery".into()),
            google: Some(Google {
                token_url: format!("http://{address}/token"),
                ..Google::new("client".into(), "secret".into())
            }),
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
         INSERT INTO awaited_client (device_id, mac, wifi) SELECT id, 'x', true FROM device;
         INSERT INTO api_key (org_id, sha256, name, role, created_by)
             VALUES ({ours}, 'x', 'ours', 'viewer', '');"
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
    let ann_id = one("SELECT id FROM account WHERE email = 'ann@example.com'").await;
    let key = one("SELECT id FROM api_key").await;
    let invitation = one("SELECT id FROM invitation WHERE email = 'open@example.com'").await;
    let state = async || -> String {
        sqlx::query_scalar(
            "SELECT concat((SELECT string_agg(s::text, ';' ORDER BY id) FROM site s),
                 (SELECT string_agg(d::text, ';' ORDER BY id) FROM device d),
                 (SELECT string_agg(r::text, ';' ORDER BY device_id, number) FROM revision r),
                 (SELECT string_agg(o::text, ';' ORDER BY id) FROM rollout o),
                 (SELECT string_agg(a::text, ';' ORDER BY device_id) FROM awaited_client a),
                 (SELECT string_agg(m::text, ';' ORDER BY account_id, org_id) FROM member m),
                 (SELECT string_agg(i::text, ';' ORDER BY id) FROM invitation i),
                 (SELECT string_agg(k::text, ';' ORDER BY id) FROM api_key k),
                 (SELECT count(*) FROM enrollment_token))",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };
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

    let (site, device) = (
        format!("/api/sites/{site}"),
        format!("/api/devices/{device}"),
    );
    let things = [
        (Method::GET, site.clone()),
        (Method::PUT, site.clone()),
        (Method::DELETE, site.clone()),
        (Method::GET, format!("{site}/preview")),
        (Method::POST, format!("{site}/token")),
        (Method::PUT, format!("{site}/auto-update")),
        (Method::DELETE, format!("{site}/auto-update")),
        (Method::PUT, format!("{site}/rolling-updates")),
        (Method::DELETE, format!("{site}/rolling-updates")),
        (Method::GET, device.clone()),
        (Method::DELETE, device.clone()),
        (Method::POST, format!("{device}/approve")),
        (Method::PUT, format!("{device}/settings")),
        (Method::GET, format!("{device}/import")),
        (Method::POST, format!("{device}/import")),
        (Method::POST, format!("{device}/cancel")),
        (Method::POST, format!("{device}/update")),
        (Method::POST, format!("{device}/scan")),
        (Method::POST, format!("{device}/restart")),
        (Method::POST, format!("{device}/log")),
        (Method::GET, format!("{device}/metrics/1")),
        (Method::GET, format!("{site}/outages/24")),
        (Method::GET, format!("{device}/outages/24")),
        (
            Method::GET,
            format!("{site}/clients/02:00:00:00:00:01/metrics/1"),
        ),
        (Method::GET, format!("{device}/revisions/1")),
        (Method::POST, format!("{device}/revisions/1/restore")),
        (Method::POST, format!("{device}/revisions/1/continue")),
        (Method::POST, format!("{device}/revisions/1/keep")),
        (Method::POST, format!("{device}/revisions/1/undo")),
    ];
    for (method, path) in &things {
        // As her own org, the things do not exist. As theirs, she has no access.
        let own = server.send(method.clone(), path, &eve, theirs, ()).await;
        assert_eq!(own.status(), StatusCode::NOT_FOUND, "{method} {path}");
        let other = server.send(method.clone(), path, &eve, ours, ()).await;
        assert_eq!(other.status(), StatusCode::FORBIDDEN, "{method} {path}");
    }
    use openwrt_mgmt_proto::portal::{ApplyRequest, apply_request::Item};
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
    let ok = StatusCode::NO_CONTENT;
    let added = server
        .program(&editor, Method::POST, "/api/sites", site.clone())
        .await;
    assert_eq!(added.0, ok);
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
