use super::*;

pub(super) async fn page_query(
    State(app): State<Arc<ReviewApplication>>,
    request: Request,
) -> Response {
    if request.method() != Method::POST {
        return ReviewError::new(StatusCode::METHOD_NOT_ALLOWED, "Metodo non consentito")
            .into_response();
    }
    let vote_access = super::votes::access(&app, &request).ok();
    let body = match to_bytes(request.into_body(), 8 * 1024 * 1024).await {
        Ok(body) => body,
        Err(_) => return ReviewError::invalid().into_response(),
    };
    let query: crate::store::PageQuery = match serde_json::from_slice(&body) {
        Ok(query) => query,
        Err(_) => return ReviewError::invalid().into_response(),
    };
    match tokio::task::spawn_blocking(move || {
        // Ordering uses the review snapshot explicitly loaded by this browser;
        // filtering must not silently refresh shared workflow state.
        let mut result = crate::store::Census::open_published(&app.collection_database)?
            .query(&query, &query.closed_pairs)?;
        if let Some(access) = vote_access {
            super::votes::attach(&app.database, &access, &query, &mut result);
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(result)
    })
    .await
    {
        Ok(Ok(value)) => response(StatusCode::OK, value),
        _ => ReviewError::invalid().into_response(),
    }
}

pub(super) fn response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(value),
    )
        .into_response()
}

pub(super) async fn api(State(app): State<Arc<ReviewApplication>>, request: Request) -> Response {
    match api_request(app, request).await {
        Ok(value) => response(StatusCode::OK, value),
        Err(error) => error.into_response(),
    }
}

async fn api_request(app: Arc<ReviewApplication>, request: Request) -> ReviewResult<Value> {
    match *request.method() {
        Method::GET => {
            let fields: Vec<(String, String)> = axum::extract::Query::try_from_uri(request.uri())
                .map_err(|_| ReviewError::invalid())?
                .0;
            if fields.len() != 1 || fields[0].0 != "dataset" || fields[0].1.is_empty() {
                return Err(ReviewError::invalid());
            }
            let dataset = fields[0].1.clone();
            let reviews = tokio::task::spawn_blocking(move || app.reviews(&dataset))
                .await
                .map_err(|_| ReviewError::unavailable())??;
            Ok(json!({"format": "editorial_reviews_v1", "reviews": reviews}))
        }
        Method::POST => {
            same_origin_json(&app, &request)?;
            let length = header_text(&request, "content-length")
                .parse::<usize>()
                .unwrap_or(0);
            if !(1..=2048).contains(&length) {
                return Err(ReviewError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Dimensione della richiesta non valida",
                ));
            }
            let reviewer = app.reviewer(&request)?;
            let bytes = to_bytes(request.into_body(), 2048)
                .await
                .map_err(|_| ReviewError::invalid())?;
            if bytes.len() != length {
                return Err(ReviewError::invalid());
            }
            let body: Submission =
                serde_json::from_slice(&bytes).map_err(|_| ReviewError::invalid())?;
            let review = tokio::task::spawn_blocking(move || app.save(body, &reviewer))
                .await
                .map_err(|_| ReviewError::unavailable())??;
            Ok(json!({"review": review}))
        }
        _ => Err(ReviewError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "Metodo non consentito",
        )),
    }
}

fn header_text<'a>(request: &'a Request, name: &str) -> &'a str {
    request
        .headers()
        .get(name)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
}

pub(super) fn same_origin_json(app: &ReviewApplication, request: &Request) -> ReviewResult<()> {
    let origin = header_text(request, "origin");
    let host = header_text(request, "host");
    let allowed = app
        .oauth
        .as_ref()
        .map(|config| config.redirect_uri.origin().ascii_serialization());
    if (!origin.is_empty()
        && if let Some(allowed) = allowed {
            origin != allowed
        } else {
            origin != format!("https://{host}") && origin != format!("http://{host}")
        })
        || matches!(
            header_text(request, "sec-fetch-site"),
            "cross-site" | "same-site"
        )
    {
        return Err(ReviewError::new(
            StatusCode::FORBIDDEN,
            "Origine non consentita",
        ));
    }
    if header_text(request, "content-type").split(';').next() != Some("application/json") {
        return Err(ReviewError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "JSON richiesto",
        ));
    }
    Ok(())
}

pub(super) async fn static_file(
    State(app): State<Arc<ReviewApplication>>,
    request: Request,
) -> Response {
    if request.uri().path().starts_with("/data/") {
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return ReviewError::new(StatusCode::METHOD_NOT_ALLOWED, "Metodo non consentito")
                .into_response();
        }
        let path = request.uri().path().trim_start_matches("/data/").to_owned();
        let head = request.method() == Method::HEAD;
        let query = request.uri().query().unwrap_or("").to_owned();
        return match tokio::task::spawn_blocking(move || published_resource(&app, &path, &query))
            .await
        {
            Ok(Ok(mut result)) => {
                if head {
                    *result.body_mut() = Body::empty();
                }
                result
            }
            Ok(Err(error)) => error.into_response(),
            Err(_) => ReviewError::unavailable().into_response(),
        };
    }
    match serve_file(&app.web_root, request).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

const IMMUTABLE: &str = "public, max-age=31536000, immutable";

fn published_resource(app: &ReviewApplication, path: &str, query: &str) -> ReviewResult<Response> {
    let census = crate::store::Census::open_published(&app.collection_database)
        .map_err(|_| ReviewError::unavailable())?;
    let publication = census
        .publication_hash()
        .map_err(|_| ReviewError::unavailable())?;
    let mut value = census
        .resource(path)
        .map_err(|_| ReviewError::new(StatusCode::NOT_FOUND, "Risorsa non disponibile"))?;
    // A report may be rebuilt under the same name (e.g. cohort refresh).
    // Only the exact publication advertised by the live manifest can be cached.
    let mut cache = "no-store";
    if let Some((view @ ("view=initial-v1" | "view=full-v1"), version)) =
        query.split_once("&publication=")
    {
        if version != publication {
            return Err(ReviewError::new(
                StatusCode::CONFLICT,
                "Raccolta aggiornata",
            ));
        }
        if value["format"] != "dashboard_summary_v1" {
            return Err(ReviewError::invalid());
        }
        cache = IMMUTABLE;
        value
            .as_object_mut()
            .ok_or_else(ReviewError::invalid)?
            .remove("article_preview");
        if view == "view=initial-v1" {
            // The initial histograms do not use the full cumulative curves.
            let metrics = value["reports"]["numeric"]
                .as_object_mut()
                .ok_or_else(ReviewError::invalid)?;
            for metric in metrics.values_mut() {
                let groups = metric["groups"]
                    .as_array_mut()
                    .ok_or_else(ReviewError::invalid)?;
                for group in groups {
                    group
                        .as_object_mut()
                        .ok_or_else(ReviewError::invalid)?
                        .remove("cumulative");
                }
            }
        }
    }
    let mut result = response(StatusCode::OK, value);
    result
        .headers_mut()
        .insert(header::CACHE_CONTROL, cache.parse().unwrap());
    if path == "manifest.json" {
        result
            .headers_mut()
            .insert("x-collection-sha256", publication.parse().unwrap());
    }
    Ok(result)
}

pub(super) fn dashboard_file(relative: &str) -> Option<&'static str> {
    let mut parts = relative.split('/');
    match (parts.next()?, parts.next(), parts.next(), parts.next()) {
        ("articles", edition, None, None) if edition.is_none_or(language) => Some("index.html"),
        ("creators", edition, None, None) if edition.is_none_or(language) => Some("creators.html"),
        ("deorphanize", edition, None, None)
            if edition.is_none_or(|edition| language(edition) && edition != "all") =>
        {
            Some("deorphanize.html")
        }
        ("page", Some(edition), Some(id), None)
            if language(edition)
                && edition != "all"
                && !id.starts_with('0')
                && id.bytes().all(|c| c.is_ascii_digit())
                && id.parse::<u64>().is_ok_and(valid_id) =>
        {
            Some("connections.html")
        }
        _ => None,
    }
}

pub(super) async fn serve_file(root: &Path, request: Request) -> ReviewResult<Response> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return Err(ReviewError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "Metodo non consentito",
        ));
    }
    let missing = || ReviewError::new(StatusCode::NOT_FOUND, "File non disponibile");
    let relative = request.uri().path().strip_prefix('/').ok_or_else(missing)?;
    let relative = match relative {
        "" => "index.html",
        "about" => "about.html",
        path if path.starts_with("assets/")
            && Path::new(path).components().all(|part| {
                matches!(part, Component::Normal(value) if value.to_str().is_some_and(|s| !s.starts_with('.')))
            }) => path,
        path => dashboard_file(path).ok_or_else(missing)?,
    };
    let root = tokio::fs::canonicalize(root).await.map_err(|_| missing())?;
    let path = tokio::fs::canonicalize(root.join(relative))
        .await
        .map_err(|_| missing())?;
    if !path.starts_with(root) {
        return Err(missing());
    }
    let file = tokio::fs::File::open(&path).await.map_err(|_| missing())?;
    let metadata = file.metadata().await.map_err(|_| missing())?;
    if !metadata.is_file() {
        return Err(missing());
    }
    let mime = match path.extension().and_then(|s| s.to_str()).unwrap_or("") {
        "html" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/vnd.microsoft.icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    };
    // Never mark an old query string pointing at a newer build immutable.
    // Hash only the small, versioned static assets, never arbitrary downloads.
    if relative.starts_with("assets/") && metadata.len() <= 2 * 1024 * 1024 {
        use sha2::{Digest, Sha256};
        let version = request
            .uri()
            .query()
            .and_then(|q| q.strip_prefix("v="))
            .or_else(|| {
                relative
                    .strip_prefix("assets/native/dashboard_")?
                    .strip_suffix(".wasm")
            });
        if let Some(version) = version.filter(|s| s.len() == 12) {
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            let mut file = file;
            file.read_to_end(&mut bytes).await.map_err(|_| missing())?;
            let digest = crate::dumps::hex_digest(Sha256::digest(&bytes));
            let cache = if version == &digest[..12] {
                IMMUTABLE
            } else {
                "no-store"
            };
            return Response::builder()
                .header(header::CONTENT_TYPE, mime)
                .header(header::CONTENT_LENGTH, bytes.len())
                .header(header::CACHE_CONTROL, cache)
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .body(if *request.method() == Method::HEAD {
                    Body::empty()
                } else {
                    Body::from(bytes)
                })
                .map_err(|_| ReviewError::unavailable());
        }
    }
    let body = if *request.method() == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(futures_util::stream::try_unfold(
            file,
            |mut file| async move {
                let mut buffer = vec![0; 65536];
                let size = file.read(&mut buffer).await?;
                buffer.truncate(size);
                Ok::<_, std::io::Error>((size > 0).then_some((buffer, file)))
            },
        ))
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, metadata.len())
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(body)
        .map_err(|_| ReviewError::unavailable())
}
