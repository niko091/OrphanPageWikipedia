use super::auth::{random_key, verified_username, WikimediaIdentity};
use super::http::serve_file;
use super::storage::client_defaults;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    root: PathBuf,
    app: Arc<ReviewApplication>,
    body: Value,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "orphanwiki-reviews-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let web = root.join("web");
        std::fs::create_dir_all(web.join("data")).unwrap();
        std::fs::write(web.join("index.html"), "<h1>Dashboard</h1>").unwrap();
        let mut entries = Vec::new();
        for lang in ["vec", "lmo"] {
            let directory = web.join(format!("data/{lang}-connections"));
            std::fs::create_dir(&directory).unwrap();
            Self::write(
                &directory.join("1.json"),
                &json!({
                    "format":"connections_v2", "connection_identity":"a".repeat(64),"census_page_count":3,
                    "pages":[{"page_id":1,"orphan":true}],"link_candidates":{"1":{"candidates":[{"page_id":2},{"page_id":3}]}}
                }),
            );
            Self::write(
                &web.join(format!("data/{lang}-metadata.json")),
                &json!({"format":"connections_metadata_v1","connection_identity":"a".repeat(64),"census_page_count":3,"metadata":{"language":lang,"complete":true,"demo":false,"finished_at":"2026-10-01T00:00:00Z"}}),
            );
            entries.push(json!({"connections_metadata_file":format!("{lang}-metadata.json"),"language":lang,"file":format!("{lang}.json"),"kind":"wiki","date":"2026-10-01T00:00:00Z","connections_dir":format!("{lang}-connections")}));
        }
        Self::write(&web.join("data/all.json"), &json!({"members":entries}));
        entries.push(json!({"language":"all","file":"all.json","kind":"aggregate"}));
        Self::write(&web.join("data/manifest.json"), &json!(entries));
        let app = Arc::new(ReviewApplication::new(
            web,
            ReviewDatabase::Sqlite(root.join("reviews.sqlite")),
        ));
        Self {
            root,
            app,
            body: json!({"dataset":"vec.json","language":"vec","source_id":2,"target_id":1,"status":"fixed","version":0}),
        }
    }

    fn write(path: &Path, value: &Value) {
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
        let data_root = path
            .ancestors()
            .find(|p| p.file_name().is_some_and(|n| n == "data"))
            .unwrap();
        let db = rusqlite::Connection::open(data_root.join("collection.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS publication(key TEXT PRIMARY KEY,data TEXT NOT NULL); CREATE TABLE IF NOT EXISTS documents(path TEXT PRIMARY KEY,data TEXT NOT NULL);").unwrap();
        db.execute(
            "INSERT OR IGNORE INTO publication VALUES('rule',?)",
            [crate::store::RULE],
        )
        .unwrap();
        db.execute(
            "INSERT OR REPLACE INTO documents VALUES(?,?)",
            rusqlite::params![
                path.strip_prefix(data_root).unwrap().to_str().unwrap(),
                serde_json::to_string(value).unwrap()
            ],
        )
        .unwrap();
    }

    fn request(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let body = body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default();
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "example.toolforge.org")
            .header("content-type", "application/json")
            .header("content-length", body.len());
        for (key, value) in headers {
            request = request.header(*key, *value);
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let state = State(self.app.clone());
            let request = request.body(Body::from(body)).unwrap();
            let response = if request.uri().path() == "/api/orphan-votes" {
                votes::handle(state, request).await
            } else {
                api(state, request).await
            };
            let status = response.status();
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            (
                status,
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                    .unwrap(),
            )
        })
    }

    fn submit(&self, body: Value) -> (StatusCode, Value) {
        self.request(Method::POST, "/api/reviews", Some(body), &[])
    }

    fn shared(&self) -> (PathBuf, Value, PathBuf, Value) {
        let path = self.app.web_root.join("data/vec-connections/1.json");
        let detail: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let metadata_path = self.app.web_root.join("data/vec-metadata.json");
        let shared: Value =
            serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
        (path, detail, metadata_path, shared)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

fn enable_oauth(f: &mut Fixture) {
    Arc::get_mut(&mut f.app).unwrap().oauth = Some(
        OAuthConfig::parse(
            "test-client".into(),
            "test-secret".into(),
            "https://example.toolforge.org/api/auth/callback",
        )
        .unwrap(),
    );
}

fn auth_call(f: &Fixture, method: Method, uri: &str, headers: &[(&str, &str)]) -> Response {
    let mut request = Request::builder().method(method).uri(uri);
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async { auth(State(f.app.clone()), request.body(Body::empty()).unwrap()).await })
}

#[test]
fn oauth_authorization_binds_browser_state_and_blocks_replay_and_redirects() {
    let mut f = Fixture::new();
    enable_oauth(&mut f);
    for uri in [
        "/api/auth/login?return_to=https://evil.invalid",
        "/api/auth/login?return_to=//evil.invalid",
        "/api/auth/login?return_to=page/vec/1%0d%0aLocation:evil",
        "/api/auth/login?return_to=articles/vec&return_to=creators/vec",
        "/api/auth/login?return_to=connections.html%3Fdataset%3Dvec.json%26page%3D1",
    ] {
        assert_eq!(
            auth_call(&f, Method::GET, uri, &[]).status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        auth_call(
            &f,
            Method::GET,
            "/api/auth/login",
            &[("sec-fetch-site", "cross-site")]
        )
        .status(),
        StatusCode::FORBIDDEN
    );
    let response = auth_call(
        &f,
        Method::GET,
        "/api/auth/login?return_to=page%2Fvec%2F1",
        &[],
    );
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(cookie.contains("HttpOnly; SameSite=Lax; Max-Age=600; Secure"));
    let browser_cookie = cookie.split(';').next().unwrap();
    let location =
        reqwest::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    assert_eq!(location.host_str(), Some("meta.wikimedia.org"));
    let params = location.query_pairs().collect::<BTreeMap<_, _>>();
    assert_eq!(params["client_id"], "test-client");
    assert_eq!(params["response_type"], "code");
    assert!(!location.as_str().contains("test-secret"));
    let state = &params["state"];
    let callback = format!("/api/auth/callback?state={state}&error=access_denied");
    assert_eq!(
        auth_call(&f, Method::GET, &callback, &[]).status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        auth_call(
            &f,
            Method::GET,
            "/api/auth/callback?state=wrong&code=unused",
            &[("cookie", browser_cookie)]
        )
        .status(),
        StatusCode::BAD_REQUEST
    );
    let response = auth_call(&f, Method::GET, &callback, &[("cookie", browser_cookie)]);
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[header::LOCATION],
        "https://example.toolforge.org/page/vec/1"
    );
    assert!(response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(
        auth_call(&f, Method::GET, &callback, &[("cookie", browser_cookie)]).status(),
        StatusCode::BAD_REQUEST
    );
    assert!(f.app.sessions.lock().unwrap().is_empty());
}

#[test]
fn authenticated_reviews_cannot_forge_authors_and_logout_revokes_writes() {
    let mut f = Fixture::new();
    enable_oauth(&mut f);
    assert_eq!(f.submit(f.body.clone()).0, StatusCode::UNAUTHORIZED);
    let key = random_key().unwrap();
    f.app.sessions.lock().unwrap().insert(
        key.clone(),
        LoginSession {
            expires: std::time::Instant::now() + Duration::from_secs(60),
            identity: Some(WikimediaIdentity {
                username: "Editor À & Test".into(),
                user_id: Some(123),
            }),
            state: String::new(),
            return_to: String::new(),
        },
    );
    let cookie = format!("orphanwiki_session={key}");
    let headers = [
        ("cookie", cookie.as_str()),
        ("origin", "https://example.toolforge.org"),
    ];
    let mut forged = f.body.clone();
    forged["reviewer"] = json!("Impersonated");
    assert_eq!(
        f.request(Method::POST, "/api/reviews", Some(forged), &headers)
            .0,
        StatusCode::BAD_REQUEST
    );
    let saved = f.request(Method::POST, "/api/reviews", Some(f.body.clone()), &headers);
    assert_eq!(saved.0, StatusCode::OK);
    assert_eq!(saved.1["review"]["reviewer"], "Editor À & Test");
    assert_eq!(
        f.request(Method::GET, "/api/reviews?dataset=vec.json", None, &[])
            .1["reviews"][0]["reviewer"],
        "Editor À & Test"
    );
    let conflict = f.request(Method::POST, "/api/reviews", Some(f.body.clone()), &headers);
    assert_eq!(conflict.0, StatusCode::CONFLICT);
    assert_eq!(conflict.1["current"], saved.1["review"]);
    assert_eq!(
        auth_call(
            &f,
            Method::POST,
            "/api/auth/logout",
            &[
                ("cookie", &cookie),
                ("origin", "https://evil.invalid"),
                ("content-type", "application/json")
            ]
        )
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        auth_call(&f, Method::GET, "/api/auth/logout", &[("cookie", &cookie)]).status(),
        StatusCode::NOT_FOUND
    );
    assert!(f.app.sessions.lock().unwrap().contains_key(&key));
    assert_eq!(
        auth_call(
            &f,
            Method::POST,
            "/api/auth/logout",
            &[
                ("cookie", &cookie),
                ("origin", "https://example.toolforge.org"),
                ("content-type", "application/json")
            ]
        )
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.request(Method::POST, "/api/reviews", Some(f.body.clone()), &headers)
            .0,
        StatusCode::UNAUTHORIZED
    );
    f.app.sessions.lock().unwrap().insert(
        key,
        LoginSession {
            expires: std::time::Instant::now() - Duration::from_secs(1),
            identity: Some(WikimediaIdentity {
                username: "Expired".into(),
                user_id: Some(123),
            }),
            state: String::new(),
            return_to: String::new(),
        },
    );
    assert_eq!(
        f.request(Method::POST, "/api/reviews", Some(f.body.clone()), &headers)
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[test]
fn oauth_server_exchange_uses_form_secret_and_bearer_profile_only() {
    use std::net::TcpListener;
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        for step in 0..2 {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                lines.push(line);
            }
            let headers = lines.join("").to_lowercase();
            if step == 0 {
                assert_eq!(lines[0], "POST /token HTTP/1.1\r\n");
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                assert!(body.contains("client_secret=test-secret"));
                assert!(body.contains("code=code%26value"));
            } else {
                assert_eq!(lines[0], "GET /profile HTTP/1.1\r\n");
                assert!(headers.contains("authorization: bearer synthetic-token"));
            }
            let body = if step == 0 {
                r#"{"access_token":"synthetic-token","refresh_token":"discard"}"#
            } else {
                r#"{"username":"Editor À & Test","sub":"123","email":"discard"}"#
            };
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        }
    });
    let config = OAuthConfig::parse(
        "test-client".into(),
        "test-secret".into(),
        "https://example.org/api/auth/callback",
    )
    .unwrap();
    assert_eq!(
        config
            .identify_at(
                "code&value",
                &format!("http://{address}/token"),
                &format!("http://{address}/profile")
            )
            .unwrap(),
        WikimediaIdentity {
            username: "Editor À & Test".into(),
            user_id: Some(123)
        }
    );
    worker.join().unwrap();
    for value in [
        json!({}),
        json!({"username":"Bad#name"}),
        json!({"username":""}),
        json!({"username":"Bad\nname"}),
    ] {
        assert!(verified_username(&value).is_err());
    }
    for callback in [
        "http://example.org/api/auth/callback",
        "https://user:secret@example.org/api/auth/callback",
        "https://example.org/api/auth/callback?secret=x",
    ] {
        assert!(OAuthConfig::parse("id".into(), "secret".into(), callback).is_err());
    }
    let local = OAuthConfig::parse(
        "id".into(),
        "secret".into(),
        "http://localhost:8000/tool/api/auth/callback",
    )
    .unwrap();
    assert_eq!(
        local.cookie("abc", 10),
        "orphanwiki_session=abc; Path=/tool/; HttpOnly; SameSite=Lax; Max-Age=10"
    );
}

#[test]
fn orphan_vote_uses_authenticated_identity_and_rendered_rank() {
    check_orphan_vote(false);
}

#[test]
fn orphan_vote_works_with_an_existing_star_rating_table() {
    check_orphan_vote(true);
}

const LEGACY_VOTE_SCHEMA: &str = "CREATE TABLE orphan_votes (
    user_id BIGINT NOT NULL, language VARCHAR(20) NOT NULL, target_id BIGINT NOT NULL,
    stars SMALLINT NOT NULL CHECK (stars BETWEEN 1 AND 5), voted_at VARCHAR(32) NOT NULL,
    dataset VARCHAR(255) NOT NULL, sort_order VARCHAR(32) NOT NULL,
    list_page BIGINT NOT NULL, page_position BIGINT NOT NULL,
    PRIMARY KEY (user_id, language, target_id))";
const LEGACY_VOTE: &str = "INSERT INTO orphan_votes VALUES
    (123,'vec',2,3,'2026-10-01T10:00:00Z','vec.json','length-desc',1,2)";
const UNSCOPED_BINARY_SCHEMA: &str = "CREATE TABLE orphan_binary_votes (
    user_id BIGINT NOT NULL, language VARCHAR(20) NOT NULL, target_id BIGINT NOT NULL,
    positive BOOLEAN NOT NULL CHECK (positive IN (0, 1)), voted_at VARCHAR(32) NOT NULL,
    dataset VARCHAR(255) NOT NULL, sort_order VARCHAR(32) NOT NULL,
    list_page BIGINT NOT NULL, page_position BIGINT NOT NULL,
    PRIMARY KEY (user_id, language, target_id))";
const UNSCOPED_BINARY_VOTE: &str = "INSERT INTO orphan_binary_votes VALUES
    (123,'vec',2,1,'2026-10-01T10:00:00Z','vec.json','date-desc',1,2)";

fn check_orphan_vote(legacy: bool) {
    let mut f = Fixture::new();
    enable_oauth(&mut f);
    let sign_in = |user_id, username: &str| {
        let key = random_key().unwrap();
        f.app.sessions.lock().unwrap().insert(
            key.clone(),
            LoginSession {
                expires: std::time::Instant::now() + Duration::from_secs(60),
                identity: Some(WikimediaIdentity {
                    username: username.into(),
                    user_id: Some(user_id),
                }),
                state: String::new(),
                return_to: String::new(),
            },
        );
        format!("orphanwiki_session={key}")
    };
    let alice = sign_in(123, "Editor");
    let bob = sign_in(456, "Another editor");
    let cards = |cookie: &str, order: &str, offset| {
        let request = Request::builder()
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .body(Body::empty())
            .unwrap();
        let access = votes::access(&f.app, &request).unwrap();
        let query = serde_json::from_value(
            json!({"kind":"cards","dataset":"vec.json","order":order,"offset":offset}),
        )
        .unwrap();
        let mut result = json!({"metadata":{"language":"vec","complete":true},"pages":[{"page_id":1},{"page_id":2}]});
        votes::attach(&f.app.database, &access, &query, &mut result);
        result["orphan_voting"]["2"].clone()
    };
    let post = |cookie: &str, origin: &str, body| {
        f.request(
            Method::POST,
            "/api/orphan-votes",
            Some(body),
            &[("cookie", cookie), ("origin", origin)],
        )
    };
    let origin = "https://example.toolforge.org";
    let guest = cards("", "candidates-desc", 16);
    assert!(guest["positive"].is_null());
    let guest_vote = json!({"positive":false,"receipt":guest["receipt"]});
    assert_eq!(
        post("", origin, guest_vote.clone()).0,
        StatusCode::UNAUTHORIZED
    );
    assert!(!f.root.join("reviews.sqlite").exists());
    let table = if legacy {
        let db = rusqlite::Connection::open(f.root.join("reviews.sqlite")).unwrap();
        db.execute_batch(LEGACY_VOTE_SCHEMA).unwrap();
        db.execute_batch(LEGACY_VOTE).unwrap();
        db.execute_batch(UNSCOPED_BINARY_SCHEMA).unwrap();
        db.execute_batch(UNSCOPED_BINARY_VOTE).unwrap();
        assert_eq!(cards(&alice, "date-desc", 0)["positive"], true);
        "orphan_binary_votes"
    } else {
        "orphan_votes"
    };
    let first = cards(&alice, "candidates-desc", 16);
    assert!(first["positive"].is_null());
    let body = json!({"positive":true,"receipt":first["receipt"]});
    assert_eq!(post("", origin, body.clone()).0, StatusCode::UNAUTHORIZED);
    assert_eq!(post(&bob, origin, body.clone()).0, StatusCode::BAD_REQUEST);
    assert_eq!(
        post(&alice, "https://other.example", body.clone()).0,
        StatusCode::FORBIDDEN
    );
    let mut forged = body.clone();
    forged["positive"] = json!(1);
    assert_eq!(post(&alice, origin, forged).0, StatusCode::BAD_REQUEST);
    assert_eq!(
        post(&alice, origin, json!({"receipt":first["receipt"]})).0,
        StatusCode::BAD_REQUEST
    );
    let mut forged = body.clone();
    forged["receipt"]["context"] = json!(body["receipt"]["context"]
        .as_str()
        .unwrap()
        .replace("\"list_page\":2", "\"list_page\":4"));
    assert_ne!(body["receipt"]["context"], forged["receipt"]["context"]);
    assert_eq!(post(&alice, origin, forged).0, StatusCode::BAD_REQUEST);
    assert_eq!(
        post(&alice, origin, guest_vote),
        (StatusCode::OK, json!({"positive":false}))
    );
    assert!(cards(&bob, "candidates-desc", 16)["positive"].is_null());
    let renamed = sign_in(123, "Renamed editor");
    let next = cards(&renamed, "length-desc", 32);
    assert!(next["positive"].is_null());
    assert_eq!(
        post(
            &renamed,
            origin,
            json!({"positive":true,"receipt":next["receipt"]})
        ),
        (StatusCode::OK, json!({"positive":true}))
    );

    let db = rusqlite::Connection::open(f.root.join("reviews.sqlite")).unwrap();
    let votes: u64 = db
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap();
    assert_eq!(votes, if legacy { 3 } else { 2 });
    let vote: (u64, String, u64, bool, String, String, String, u64, u64) = db.query_row(
        &format!("SELECT user_id,language,target_id,positive,voted_at,dataset,sort_order,list_page,page_position FROM {table} WHERE sort_order='length-desc'"),
        [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?)),
    ).unwrap();
    assert_eq!(
        (vote.0, vote.1.as_str(), vote.2, vote.3),
        (123, "vec", 2, true)
    );
    assert!(
        chrono::DateTime::parse_from_rfc3339(&vote.4)
            .unwrap()
            .offset()
            .local_minus_utc()
            == 0
    );
    assert_eq!(
        (vote.5.as_str(), vote.6.as_str(), vote.7, vote.8),
        ("vec.json", "length-desc", 3, 2)
    );
    let bob_vote = cards(&bob, "candidates-desc", 16);
    assert_eq!(
        post(
            &bob,
            origin,
            json!({"positive":false,"receipt":bob_vote["receipt"]})
        )
        .0,
        StatusCode::OK
    );
    assert_eq!(
        post(
            &renamed,
            origin,
            json!({"positive":null,"receipt":next["receipt"]})
        ),
        (StatusCode::OK, json!({"positive":null}))
    );
    assert!(cards(&renamed, "length-desc", 32)["positive"].is_null());
    assert_eq!(cards(&renamed, "candidates-desc", 0)["positive"], false);
    assert_eq!(cards(&bob, "candidates-desc", 16)["positive"], false);
    if legacy {
        assert_eq!(
            db.query_row("SELECT stars FROM orphan_votes", [], |row| row
                .get::<_, u8>(0))
                .unwrap(),
            3
        );
    }
}

#[test]
fn obsolete_review_schema_errors_without_altering_existing_rows() {
    let f = Fixture::new();
    let db = rusqlite::Connection::open(f.root.join("reviews.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE editorial_reviews (language TEXT,source_id INTEGER,target_id INTEGER,status TEXT,version INTEGER,updated_at TEXT,PRIMARY KEY(language,target_id,source_id));
        INSERT INTO editorial_reviews VALUES ('vec',2,1,'fixed',4,'2026-10-01T00:00:00Z');").unwrap();
    let result = f.request(Method::GET, "/api/reviews?dataset=vec.json", None, &[]);
    assert_eq!(result.0, StatusCode::SERVICE_UNAVAILABLE);
    let stored: (u64, String) = db
        .query_row("SELECT version,status FROM editorial_reviews", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(stored, (4, "fixed".into()));
    assert!(db
        .prepare("SELECT reviewer FROM editorial_reviews")
        .is_err());
}

#[test]
fn persistence_reopening_language_scope_and_private_schema() {
    let f = Fixture::new();
    let read = || f.request(Method::GET, "/api/reviews?dataset=all.json", None, &[]);
    assert_eq!(read().1["reviews"], json!([]));
    let (status, first) = f.submit(f.body.clone());
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["review"]["version"], 1);
    let conflict = f.submit(f.body.clone());
    assert_eq!(conflict.0, StatusCode::CONFLICT);
    assert_eq!(conflict.1["current"], first["review"]);
    for (version, status) in [(1, "bad_link"), (2, "not_fixed")] {
        let mut body = f.body.clone();
        body["version"] = json!(version);
        body["status"] = json!(status);
        assert_eq!(f.submit(body).0, StatusCode::OK);
    }
    assert_eq!(read().1["reviews"][0]["status"], "not_fixed");
    assert_eq!(
        f.request(Method::GET, "/api/reviews?dataset=lmo.json", None, &[])
            .1["reviews"],
        json!([])
    );
    let db = rusqlite::Connection::open(f.root.join("reviews.sqlite")).unwrap();
    let names = db
        .prepare("PRAGMA table_info(editorial_reviews)")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(names, COLUMNS.split(", ").collect::<Vec<_>>());
    let mut invalid = f.body.clone();
    invalid["source_id"] = json!(3);
    invalid["version"] = json!(8);
    assert_eq!(f.submit(invalid).0, StatusCode::CONFLICT);
    assert_eq!(read().1["reviews"].as_array().unwrap().len(), 1); // Failed first update rolls back its insertion.
}

#[test]
fn concurrent_writers_do_not_overwrite_each_other() {
    let f = Fixture::new();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let handles = (0..2)
        .map(|_| {
            let app = f.app.clone();
            let body = f.body.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                app.save(serde_json::from_value(body).unwrap(), "")
                    .map_err(|e| e.status)
            })
        })
        .collect::<Vec<_>>();
    barrier.wait();
    let results = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(StatusCode::CONFLICT)))
            .count(),
        1
    );
}

#[test]
fn invalid_submissions_and_unapproved_pairs_never_create_database() {
    let f = Fixture::new();
    for (key, value) in [
        ("status", json!("anything")),
        ("source_id", json!(true)),
        ("source_id", json!(1)),
        ("source_id", json!(9007199254740992u64)),
        ("target_id", json!(0)),
        ("version", json!(-1)),
        ("version", json!(true)),
        ("version", json!(1.0)),
        ("language", json!("../vec")),
        ("dataset", json!("../vec.json")),
        ("dataset", json!("unapproved.json")),
        ("source_id", json!(999)),
        ("language", json!("en")),
        ("wikitext", json!("never persisted")),
    ] {
        let mut body = f.body.clone();
        body[key] = value;
        assert!(
            matches!(f.submit(body).0.as_u16(), 400 | 404 | 422),
            "{key}"
        );
    }
    assert!(!f.root.join("reviews.sqlite").exists());
}

#[test]
fn shared_metadata_rejects_stale_identities_counts_and_embedded_metadata() {
    let f = Fixture::new();
    let (path, detail, metadata_path, shared) = f.shared();
    for (key, value) in [
        ("format", json!("wrong")),
        ("connection_identity", json!("b".repeat(64))),
        ("census_page_count", json!(4)),
        ("census_page_count", json!(true)),
        ("metadata", Value::Null),
    ] {
        let mut changed = shared.clone();
        changed[key] = value;
        Fixture::write(&metadata_path, &changed);
        assert_eq!(f.submit(f.body.clone()).0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    Fixture::write(&metadata_path, &shared);
    for (key, value) in [
        ("connection_identity", json!("b".repeat(64))),
        ("census_page_count", json!(3.0)),
        ("metadata", shared["metadata"].clone()),
        ("format", json!("connections_v1")),
    ] {
        let mut changed = detail.clone();
        changed[key] = value;
        Fixture::write(&path, &changed);
        assert_eq!(f.submit(f.body.clone()).0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    Fixture::write(&path, &detail);
    for (key, value) in [
        ("language", json!("en")),
        ("finished_at", json!("old")),
        ("complete", json!(false)),
        ("demo", json!(true)),
    ] {
        let mut changed = shared.clone();
        changed["metadata"][key] = value;
        Fixture::write(&metadata_path, &changed);
        assert_eq!(f.submit(f.body.clone()).0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    Fixture::write(&metadata_path, &shared);
    assert_eq!(f.submit(f.body.clone()).0, StatusCode::OK);
    let mut body = f.body.clone();
    body["dataset"] = json!("all.json");
    body["language"] = json!("lmo");
    assert_eq!(f.submit(body).0, StatusCode::OK);
}

#[test]
fn http_contract_blocks_cross_origin_forms_duplicate_queries_and_wrong_methods() {
    let f = Fixture::new();
    for headers in [
        vec![("origin", "https://other.example")],
        vec![("sec-fetch-site", "cross-site")],
        vec![("sec-fetch-site", "same-site")],
    ] {
        assert_eq!(
            f.request(Method::POST, "/api/reviews", Some(f.body.clone()), &headers)
                .0,
            StatusCode::FORBIDDEN
        );
    }
    for uri in [
        "/api/reviews",
        "/api/reviews?dataset=vec.json&dataset=lmo.json",
        "/api/reviews?dataset=vec.json&other=1",
    ] {
        assert_eq!(
            f.request(Method::GET, uri, None, &[]).0,
            StatusCode::BAD_REQUEST
        );
    }
    for method in [Method::DELETE, Method::HEAD] {
        assert_eq!(
            f.request(method, "/api/reviews", None, &[]).0,
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    let mut oversized = f.body.clone();
    oversized["text"] = json!("x".repeat(3000));
    assert_eq!(f.submit(oversized).0, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!f.root.join("reviews.sqlite").exists());
}

#[test]
fn static_files_stream_and_paths_cannot_escape_web_root() {
    let f = Fixture::new();
    for (file, title) in [
        ("creators.html", "Creators"),
        ("deorphanize.html", "Deorphanize"),
        ("connections.html", "Connections"),
        ("about.html", "About"),
    ] {
        std::fs::write(f.app.web_root.join(file), title).unwrap();
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        std::fs::create_dir_all(f.app.web_root.join("assets")).unwrap();
        std::fs::write(f.app.web_root.join("assets/test.js"), "abc").unwrap();
        for (version, policy) in [
            ("ba7816bf8f01", "public, max-age=31536000, immutable"),
            ("000000000000", "no-store"),
        ] {
            let response = serve_file(
                &f.app.web_root,
                Request::builder()
                    .uri(format!("/assets/test.js?v={version}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(response.headers()[header::CACHE_CONTROL], policy);
            assert_eq!(
                to_bytes(response.into_body(), 100).await.unwrap().as_ref(),
                b"abc"
            );
        }
        for (path, html) in [
            ("/", "<h1>Dashboard</h1>"),
            ("/articles/vec", "<h1>Dashboard</h1>"),
            ("/creators/all", "Creators"),
            ("/deorphanize", "Deorphanize"),
            ("/deorphanize/vec", "Deorphanize"),
            ("/page/vec/2610", "Connections"),
            ("/about", "About"),
        ] {
            for method in [Method::GET, Method::HEAD] {
                let response = serve_file(
                    &f.app.web_root,
                    Request::builder()
                        .method(method.clone())
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
                assert_eq!(
                    response.headers()[header::CONTENT_LENGTH],
                    html.len().to_string()
                );
                let bytes = to_bytes(response.into_body(), 100).await.unwrap();
                assert_eq!(
                    bytes.as_ref(),
                    if method == Method::GET {
                        html.as_bytes()
                    } else {
                        b""
                    }
                );
            }
        }
        for path in [
            "/../secret",
            "/data/../../secret",
            "/.env",
            "/editorial.sqlite",
            "/index.html?dataset=vec.json",
            "/creators.html?dataset=vec.json",
            "/deorphanize.html?dataset=vec.json",
            "/connections.html?dataset=vec.json&page=1",
            "/about.html",
            "/page/all/2610",
            "/page/vec/02610",
            "/page/vec/9007199254740992",
            "/page/vec/2610/extra",
            "/creators/%2E%2E",
        ] {
            assert_eq!(
                serve_file(
                    &f.app.web_root,
                    Request::builder().uri(path).body(Body::empty()).unwrap()
                )
                .await
                .unwrap_err()
                .status,
                StatusCode::NOT_FOUND
            );
        }
        #[cfg(unix)]
        {
            std::fs::write(f.root.join("secret"), "private").unwrap();
            std::os::unix::fs::symlink(f.root.join("secret"), f.app.web_root.join("data/outside"))
                .unwrap();
            assert_eq!(
                serve_file(
                    &f.app.web_root,
                    Request::builder()
                        .uri("/data/outside")
                        .body(Body::empty())
                        .unwrap()
                )
                .await
                .unwrap_err()
                .status,
                StatusCode::NOT_FOUND
            );
        }
    });
}

#[test]
fn mariadb_persistence_conflicts_and_rollback_on_isolated_test_database() {
    let Ok(url) = std::env::var("ORPHANWIKI_TEST_MYSQL_URL") else {
        return;
    };
    let options = mysql::Opts::from_url(&url).expect("Invalid isolated test database URL");
    assert_eq!(options.get_db_name(), Some("orphanwiki_test"));
    assert!(matches!(
        options.get_ip_or_hostname().as_ref(),
        "127.0.0.1" | "localhost"
    ));
    let mut f = Fixture::new();
    Arc::get_mut(&mut f.app).unwrap().database = ReviewDatabase::Mysql(options.clone());
    let mut connection = mysql::Conn::new(options).unwrap();
    connection
        .query_drop("DROP TABLE IF EXISTS editorial_reviews")
        .unwrap();
    assert_eq!(f.submit(f.body.clone()).0, StatusCode::OK);
    let conflict = f.submit(f.body.clone());
    assert_eq!(conflict.0, StatusCode::CONFLICT);
    assert_eq!(conflict.1["current"]["status"], "fixed");
    let mut stale = f.body.clone();
    stale["source_id"] = json!(3);
    stale["version"] = json!(8);
    assert_eq!(f.submit(stale).0, StatusCode::CONFLICT);
    let (status, read) = f.request(Method::GET, "/api/reviews?dataset=all.json", None, &[]);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["reviews"].as_array().unwrap().len(), 1);
    let columns: Vec<mysql::Row> = connection
        .query("SHOW COLUMNS FROM editorial_reviews")
        .unwrap();
    assert_eq!(
        columns
            .into_iter()
            .map(|r| r.get::<String, _>(0).unwrap())
            .collect::<Vec<_>>(),
        COLUMNS.split(", ").collect::<Vec<_>>()
    );
    connection
        .query_drop("DROP TABLE editorial_reviews")
        .unwrap();
    connection
        .query_drop("DROP TABLE IF EXISTS orphan_votes")
        .unwrap();
    let mut votes = f.app.database.connect_votes().unwrap();
    assert!(votes
        .votes(123, "vec", "candidates-desc", &[1])
        .unwrap()
        .is_empty());
    let context = votes::VoteContext {
        dataset: "vec.json".into(),
        language: "vec".into(),
        target_id: 1,
        sort_order: "candidates-desc".into(),
        list_page: 2,
        page_position: 1,
    };
    votes.save_vote(123, &context, false).unwrap();
    assert_eq!(
        votes.votes(123, "vec", "candidates-desc", &[1]).unwrap(),
        BTreeMap::from([(1, false)])
    );
    assert!(connection
        .query_drop("UPDATE orphan_votes SET positive=2")
        .is_err());
    votes.save_vote(123, &context, true).unwrap();
    assert_eq!(
        votes.votes(123, "vec", "candidates-desc", &[1]).unwrap(),
        BTreeMap::from([(1, true)])
    );
    assert!(votes
        .votes(456, "vec", "candidates-desc", &[1])
        .unwrap()
        .is_empty());
    votes.delete_vote(123, &context).unwrap();
    assert!(votes
        .votes(123, "vec", "candidates-desc", &[1])
        .unwrap()
        .is_empty());
    let mut reopened = f.app.database.connect_votes().unwrap();
    assert!(reopened
        .votes(123, "vec", "candidates-desc", &[1])
        .unwrap()
        .is_empty());
    connection.query_drop("DROP TABLE orphan_votes").unwrap();

    connection
        .query_drop("DROP TABLE IF EXISTS orphan_binary_votes")
        .unwrap();
    connection.query_drop(LEGACY_VOTE_SCHEMA).unwrap();
    connection.query_drop(LEGACY_VOTE).unwrap();
    connection.query_drop(UNSCOPED_BINARY_SCHEMA).unwrap();
    connection.query_drop(UNSCOPED_BINARY_VOTE).unwrap();
    let legacy_context = votes::VoteContext {
        target_id: 2,
        ..context
    };
    let mut votes = f.app.database.connect_votes().unwrap();
    assert_eq!(
        votes.votes(123, "vec", "date-desc", &[2]).unwrap(),
        BTreeMap::from([(2, true)])
    );
    assert!(votes
        .votes(123, "vec", "candidates-desc", &[2])
        .unwrap()
        .is_empty());
    votes.save_vote(123, &legacy_context, false).unwrap();
    let mut reopened = f.app.database.connect_votes().unwrap();
    assert_eq!(
        reopened.votes(123, "vec", "candidates-desc", &[2]).unwrap(),
        BTreeMap::from([(2, false)])
    );
    reopened.delete_vote(123, &legacy_context).unwrap();
    assert!(reopened
        .votes(123, "vec", "candidates-desc", &[2])
        .unwrap()
        .is_empty());
    assert_eq!(
        reopened.votes(123, "vec", "date-desc", &[2]).unwrap(),
        BTreeMap::from([(2, true)])
    );
    assert_eq!(
        connection
            .query_first::<u8, _>("SELECT stars FROM orphan_votes")
            .unwrap(),
        Some(3)
    );
    connection
        .query_drop("DROP TABLE orphan_binary_votes")
        .unwrap();
    connection.query_drop("DROP TABLE orphan_votes").unwrap();
}

#[test]
fn toolsdb_defaults_and_missing_configuration_are_explicit() {
    let settings = client_defaults(
        "[other]\nuser=ignored\n[client]\nuser=s123\npassword='synthetic secret'\nport=3307\n",
    )
    .unwrap();
    assert_eq!(settings["user"], "s123");
    assert_eq!(settings["password"], "synthetic secret");
    assert!(client_defaults("[client]\npassword='unclosed").is_err());
    assert!(matches!(
        ReviewDatabase::Unconfigured.connect(),
        Err(ReviewError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            ..
        })
    ));
}
