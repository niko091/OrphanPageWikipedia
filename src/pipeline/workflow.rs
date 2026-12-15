use super::*;

pub(super) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(super) fn arguments(name: &str, pairs: &[(&str, String)]) -> Vec<String> {
    let mut args = vec![name.into()];
    append_options(&mut args, pairs);
    args
}

pub(super) fn append_options(args: &mut Vec<String>, pairs: &[(&str, String)]) {
    for (name, value) in pairs {
        args.push(format!("--{name}"));
        args.push(value.clone());
    }
}

pub(super) fn with_languages(mut arguments: Vec<String>, languages: &[String]) -> Vec<String> {
    arguments.push("--languages".into());
    arguments.extend_from_slice(languages);
    arguments
}

fn checkpoint_message(reason: &str) -> &str {
    match reason {
        "forced" => "forced rerun",
        "missing_checkpoint" => "no saved checkpoint",
        "source_mismatch" => "sources changed",
        "missing_output" => "output missing",
        "output_mismatch" => "output changed",
        "stage_table_mismatch" => "staging tables failed verification",
        "definition_mismatch" => "History definition mismatch",
        "verified_reuse" => "verified for reuse",
        other => other,
    }
}

/// Delete only verified downloads inside the pipeline's owned work area. Check
/// every path before removing any; never accept a manifest pointing elsewhere.
pub(super) fn remove_downloads(
    manifest: &Path,
    metadata: &Value,
    root: &Path,
) -> PipelineResult<()> {
    let root = root.canonicalize()?;
    // Mirror files are read in place. The work area does not own them.
    let mirrored = metadata["files"]
        .as_object()
        .ok_or("File del manifest mancanti")?
        .values()
        .filter(|item| item["mirror"] == true)
        .filter_map(|item| item["path"].as_str().map(PathBuf::from))
        .collect::<Vec<_>>();
    let mut files = Vec::new();
    for path in fetched_outputs(manifest, metadata)?.into_iter().skip(1) {
        if !path.exists() || mirrored.contains(&path) {
            continue;
        }
        let resolved = path.canonicalize()?;
        if !resolved.starts_with(&root)
            || std::fs::symlink_metadata(&path)?.file_type().is_symlink()
        {
            return Err("Il dump da eliminare non appartiene all'area di lavoro".into());
        }
        files.push(path);
    }
    for path in files {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// A ready publication no longer depends on graphs, supplements or caches.
/// Retain checksums of its exact files and original manifests so publication can
/// be retried after those bulky inputs have been reclaimed.
fn publication_files(options: &PipelineOptions) -> PipelineResult<Value> {
    fn visit(folder: &Path, files: &mut Map<String, Value>) -> PipelineResult<()> {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                visit(&entry.path(), files)?;
            } else if kind.is_file() {
                if entry.file_name() != ".publication-ready.json" {
                    files.insert(
                        path_text(&entry.path()),
                        json!(dumps::file_sha256(&entry.path())?),
                    );
                }
            } else {
                return Err("Risorsa privata della pubblicazione non regolare".into());
            }
        }
        Ok(())
    }
    let mut files = Map::new();
    visit(&options.output_dir, &mut files)?;
    for (_, database) in &options.selected {
        for name in [
            format!(
                "manifest-{}-{}.json",
                options.sql_release, options.history_release
            ),
            format!("content-{}.json", options.content_release),
        ] {
            let path = options.dump_root.join(database).join(name);
            files.insert(path_text(&path), json!(dumps::file_sha256(&path)?));
        }
    }
    Ok(Value::Object(files))
}

fn clear_collection_area(folder: &Path, role: &str, identity: &Value) -> PipelineResult<()> {
    if !dumps::collection_area(folder, role)?
        || read_json(&folder.join(".owner.json"))? != *identity
    {
        return Err("Area temporanea non appartenente alla raccolta".into());
    }
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_name() == ".owner.json" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else if role == "staging"
            && kind.is_symlink()
            && entry.path().extension().is_some_and(|ext| ext == "sqlite")
        {
            // Unlink only the private reference, never its borrowed database.
            std::fs::remove_file(entry.path())?;
        } else if kind.is_file() {
            dumps::remove_owned_file(folder, &entry.path())?;
        } else {
            return Err("File non regolare nell'area temporanea".into());
        }
    }
    Ok(())
}

fn content_command(options: &PipelineOptions) -> Vec<String> {
    let mut command = arguments(
        "fetch-content",
        &[
            ("languages-file", path_text(&options.languages_file)),
            ("content-release", options.content_release.clone()),
            ("root", path_text(&options.dump_root)),
        ],
    );
    if let Some(mirror) = &options.dump_mirror {
        append_options(&mut command, &[("mirror", path_text(mirror))]);
    }
    command
}

fn content_checkpoint(
    options: &PipelineOptions,
    state: &StepState,
    language: &str,
    database: &str,
    manifest: &Path,
) -> bool {
    let inputs = json!({"language":language,"database":database,"release":options.content_release,"dump_root":path_text(&options.dump_root)});
    read_json(manifest)
        .and_then(|meta| fetched_outputs(manifest, &meta))
        .is_ok_and(|files| {
            state.reason(&format!("content-fetch:{language}"), &inputs, &files) == "verified_reuse"
        })
}

pub(super) fn collection_workflow(
    options: &PipelineOptions,
    steps: &mut impl Steps,
) -> PipelineResult<()> {
    let Some(destination) = &options.collection_database else {
        return workflow(options, steps);
    };
    if options.plan {
        steps.log(&format!(
            "PLAN database {}: remove SQL and History dumps after import, keep multi-edition XML through mention checks",
            destination.display()
        ))?;
        return workflow(options, steps);
    }
    let identity = json!({"rule":crate::store::RULE,"editorial_ranking":crate::store::EDITORIAL_RANKING,"languages":options.selected,"sql_release":options.sql_release,
        "history_release":options.history_release,"content_release":options.content_release,
        "languages_sha256":dumps::file_sha256(&options.languages_file)?,"topics_sha256":dumps::file_sha256(&options.model_config)?,
        "categories_sha256":dumps::file_sha256(&options.root.join("config/categories.json"))?,
        "quality_sha256":dumps::file_sha256(&options.root.join("config/quality.json"))?});
    let hash = dumps::canonical_json_sha256(&identity)?;
    // Keep ownership/checkpoint paths tied to acquisition. A changed analysis
    // rule invalidates prepared publications without discarding verified imports.
    let mut publication_identity = identity.clone();
    publication_identity["orphan_rule"] = json!(dumps::ORPHAN_RULE);
    let parent = destination
        .parent()
        .ok_or("Directory del database mancante")?;
    std::fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(destination.with_extension("lock"))?;
    lock.try_lock()
        .map_err(|_| "Un'altra pipeline sta pubblicando la raccolta")?;
    let mut private = options.clone();
    let directories = [
        options
            .dump_root
            .join(format!(".collection-{}-downloads", &hash[..16])),
        options
            .import_dir
            .join(format!(".collection-{}-imports", &hash[..16])),
        options
            .work_dir
            .join(format!(".collection-{}-staging", &hash[..16])),
        options
            .output_dir
            .join(format!(".collection-{}-exports", &hash[..16])),
    ];
    let cleanup = || -> PipelineResult<()> {
        for (directory, role) in
            directories
                .iter()
                .zip(["downloads", "imports", "staging", "exports"])
        {
            if directory.exists() {
                if !dumps::collection_area(directory, role)?
                    || read_json(&directory.join(".owner.json"))? != identity
                {
                    return Err("Area temporanea non appartenente alla raccolta".into());
                }
                std::fs::remove_dir_all(directory)?;
            }
        }
        Ok(())
    };
    if !options.force
        && crate::store::Census::open(destination)
            .and_then(|db| {
                db.verify()?;
                db.identity()
            })
            .ok()
            .as_ref()
            == Some(&publication_identity)
    {
        steps.log("REUSE collection: published database matches releases and configuration")?;
        cleanup()?;
        return Ok(());
    }
    for (directory, role) in directories
        .iter()
        .zip(["downloads", "imports", "staging", "exports"])
    {
        if directory.exists() {
            if !dumps::collection_area(directory, role)?
                || read_json(&directory.join(".owner.json"))? != identity
            {
                return Err("Area temporanea non appartenente alla raccolta".into());
            }
        } else {
            std::fs::create_dir_all(directory)?;
            dumps::DumpClient::<dumps::WikimediaHttp>::write_json(
                &directory.join(".owner.json"),
                &identity,
            )?;
        }
    }
    private.dump_root = directories[0].clone();
    private.import_dir = directories[1].clone();
    private.work_dir = directories[2].clone();
    private.output_dir = directories[3].clone();
    let ready_path = private.output_dir.join(".publication-ready.json");
    let ready = if options.force {
        false
    } else {
        (|| -> PipelineResult<bool> {
            let saved = read_json(&ready_path)?;
            Ok(saved["identity"] == publication_identity
                && saved["files"] == publication_files(&private)?)
        })()
        .unwrap_or(false)
    };
    if ready && private.selected.len() > 1 {
        let state = StepState::open(private.dump_root.join("pipeline-state.json"))?;
        for (language, database) in &private.selected {
            let manifest = private
                .dump_root
                .join(database)
                .join(format!("content-{}.json", private.content_release));
            if !content_checkpoint(&private, &state, language, database, &manifest) {
                steps.run(
                    &format!("{language} XML recovery for mention checks"),
                    &with_languages(content_command(&private), std::slice::from_ref(language)),
                )?;
            }
        }
    }
    if ready {
        steps.log("REUSE prepared exports: files and manifest verified")?;
    } else {
        workflow(&private, steps)?;
        dumps::DumpClient::<dumps::WikimediaHttp>::write_json(
            &ready_path,
            &json!({"identity":publication_identity,"files":publication_files(&private)?}),
        )?;
    }
    clear_collection_area(&private.import_dir, "imports", &identity)?;
    clear_collection_area(&private.work_dir, "staging", &identity)?;
    steps.log("CLEANUP removed graphs, supplements and caches before publication")?;
    steps.log("PUBLISH complete collection database atomically")?;
    crate::store::publish(&private.output_dir, destination, &publication_identity)?;
    cleanup()?;
    steps.log("PUBLISHED collection, cleaned up dumps and staging files")?;
    Ok(())
}

pub(super) fn workflow(options: &PipelineOptions, steps: &mut impl Steps) -> PipelineResult<()> {
    let languages = options
        .selected
        .iter()
        .map(|(l, _)| l.clone())
        .collect::<Vec<_>>();
    steps.log(&format!("EDITIONS {}", languages.join(" ")))?;
    let mut fetch = arguments(
        "fetch-dumps",
        &[
            ("languages-file", path_text(&options.languages_file)),
            ("sql-release", options.sql_release.clone()),
            ("history-release", options.history_release.clone()),
            ("root", path_text(&options.dump_root)),
        ],
    );
    let content = content_command(options);
    if let Some(mirror) = &options.dump_mirror {
        append_options(&mut fetch, &[("mirror", path_text(mirror))]);
    }
    if options.plan {
        let mut sql = with_languages(fetch, &languages);
        sql.push("--plan".into());
        let mut xml = with_languages(content, &languages);
        xml.push("--plan".into());
        steps.run("SQL and History download plan", &sql)?;
        steps.run("current-content XML plan", &xml)?;
        return Ok(());
    }
    std::fs::create_dir_all(&options.dump_root)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(options.dump_root.join("pipeline.lock"))?;
    lock.try_lock()
        .map_err(|_| "Un'altra pipeline sta usando gli stessi checkpoint")?;
    let _lock = lock;
    let mut state = StepState::open(options.dump_root.join("pipeline-state.json"))?;
    if options.collection_database.is_none() {
        let mut missing = Vec::new();
        for edition in &options.selected {
            let (language, database) = edition;
            let inputs = json!({"language":language,"database":database,"sql_release":options.sql_release,"history_release":options.history_release,"dump_root":path_text(&options.dump_root)});
            let outputs = manifest_for(options, language, database)
                .and_then(|(path, meta)| fetched_outputs(&path, &meta).ok())
                .unwrap_or_default();
            let key = format!("fetch:{language}");
            let reason = state.reason(&key, &inputs, &outputs);
            steps.log(&format!(
                "CHECKPOINT {language} downloads: {}",
                checkpoint_message(if options.force { "forced" } else { reason })
            ))?;
            if !options.force && !outputs.is_empty() && reason == "verified_reuse" {
                steps.log(&format!(
                    "REUSE {language} downloads: verified and unchanged"
                ))?;
                state.save(&key, inputs, &outputs)?;
            } else {
                missing.push(language.clone());
            }
        }
        if !missing.is_empty() {
            steps.run(
                &format!("{} downloads", missing.join(" ")),
                &with_languages(fetch.clone(), &missing),
            )?;
        }
    }
    let mut manifests = BTreeMap::new();
    let mut graph_paths = Vec::new();
    for (language, database) in &options.selected {
        let stage = options
            .work_dir
            .join(format!("{database}-{}.sqlite", options.sql_release));
        let borrowed = stage.is_symlink();
        if borrowed {
            let (path, meta) = manifest_for(options, language, database)
                .ok_or("Manifest dello staging esterno mancante")?;
            if options.force
                || imported_reason(
                    &options.import_dir.join(format!("{language}-raw.json")),
                    &options.import_dir.join(format!("{language}-history.json")),
                    &stage,
                    &path,
                    &meta,
                    false,
                ) != "verified_reuse"
            {
                return Err(format!("Staging SQL esterno non riutilizzabile: {language}").into());
            }
            steps.log(&format!("REUSE {language} linked SQL staging (read-only)"))?;
        } else if options.collection_database.is_some() {
            let imported = manifest_for(options, language, database).is_some_and(|(path, meta)| {
                imported_reason(
                    &options.import_dir.join(format!("{language}-raw.json")),
                    &options.import_dir.join(format!("{language}-history.json")),
                    &options
                        .work_dir
                        .join(format!("{database}-{}.sqlite", options.sql_release)),
                    &path,
                    &meta,
                    true,
                ) == "verified_reuse"
            });
            if options.force || !imported {
                steps.run(
                    &format!("{language} downloads"),
                    &with_languages(fetch.clone(), std::slice::from_ref(language)),
                )?;
            }
        }
        let (manifest, metadata) = manifest_for(options, language, database)
            .ok_or("Download terminato senza tutti i manifest richiesti")?;
        let fetch_inputs = json!({"language":language,"database":database,"sql_release":options.sql_release,"history_release":options.history_release,"dump_root":path_text(&options.dump_root)});
        let fetched = fetched_outputs(&manifest, &metadata)?;
        if fetched.iter().all(|p| p.is_file()) {
            state.save(&format!("fetch:{language}"), fetch_inputs, &fetched)?;
        }
        let manifest_sha = dumps::file_sha256(&manifest)?;
        manifests.insert(language.clone(), manifest_sha.clone());
        let graph = options.import_dir.join(format!("{language}-raw.json"));
        let history = options.import_dir.join(format!("{language}-history.json"));
        let inputs = json!({"manifest_sha256":manifest_sha,"graph":path_text(&graph),"history":path_text(&history),"stage":path_text(&stage),"history_rule":dumps::HISTORY_RULE});
        let outputs = vec![graph.clone(), history.clone(), stage.clone()];
        let key = format!("import:{language}");
        let saved = state.reason(&key, &inputs, &outputs);
        let reason = if options.force {
            "forced"
        } else if !borrowed && saved == "verified_reuse" {
            saved
        } else {
            imported_reason(&graph, &history, &stage, &manifest, &metadata, true)
        };
        steps.log(&format!(
            "CHECKPOINT {language} import: {}; saved: {}",
            checkpoint_message(reason),
            checkpoint_message(saved)
        ))?;
        if reason == "verified_reuse" {
            steps.log(&format!(
                "REUSE {language} import: complete graph, History and checkpoints"
            ))?;
        } else {
            let graph_reason = if options.force {
                "forced"
            } else {
                imported_reason(&graph, &history, &stage, &manifest, &metadata, false)
            };
            let history_only = graph_reason == "verified_reuse";
            let mut command = arguments(
                if history_only {
                    "import-history"
                } else {
                    "import-dumps"
                },
                &[
                    ("manifest", path_text(&manifest)),
                    (
                        "output",
                        path_text(if history_only { &history } else { &graph }),
                    ),
                    ("work-dir", path_text(&options.work_dir)),
                    ("history-cache-mib", options.history_cache_mib.to_string()),
                    (
                        "history-commit-rows",
                        options.history_commit_rows.to_string(),
                    ),
                ],
            );
            if !history_only {
                command.extend(["--history-output".into(), path_text(&history)]);
            }
            steps.run(
                &format!(
                    "{language} {}",
                    if history_only {
                        "History refresh"
                    } else {
                        "import"
                    }
                ),
                &command,
            )?;
            if imported_reason(&graph, &history, &stage, &manifest, &metadata, true)
                != "verified_reuse"
            {
                return Err(format!(
                    "Importazione {language} terminata senza checkpoint completi verificabili"
                )
                .into());
            }
        }
        state.save(&key, inputs, &outputs)?;
        if !borrowed && options.collection_database.is_some() {
            remove_downloads(&manifest, &metadata, &options.dump_root)?;
        }
        graph_paths.push(graph);
    }
    let model = read_json(&options.model_config)?;
    let mut censuses = BTreeMap::new();
    let mut missing_topics = Vec::new();
    for (language, database) in &options.selected {
        let graph = options.import_dir.join(format!("{language}-raw.json"));
        let hash = dumps::file_sha256(&graph)?;
        let connection = rusqlite::Connection::open_with_flags(
            options
                .work_dir
                .join(format!("{database}-{}.sqlite", options.sql_release)),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let count =
            connection.query_row("SELECT COUNT(*) FROM pages", [], |row| row.get::<_, u64>(0))?;
        let checkpoint = options.import_dir.join(format!("{language}-topics.json"));
        if !options.force && topics_match(&checkpoint, &graph, &hash, language, &model, count) {
            steps.log(&format!(
                "REUSE {language} topics: complete model checkpoint, unchanged graph"
            ))?;
        } else {
            missing_topics.push(language.clone());
        }
        censuses.insert(language.clone(), count);
    }
    if !missing_topics.is_empty() {
        let command = arguments(
            "topics",
            &[
                ("input-dir", path_text(&options.import_dir)),
                ("output-dir", path_text(&options.import_dir)),
                ("languages-file", path_text(&options.languages_file)),
                ("model", path_text(&options.model)),
                ("model-config", path_text(&options.model_config)),
                ("work-dir", path_text(&options.work_dir)),
                (
                    "time-budget-seconds",
                    options.topic_budget_seconds.to_string(),
                ),
                ("batch-size", options.topic_batch_size.to_string()),
            ],
        );
        steps.run(
            &format!("{} inference (64 topics)", missing_topics.join(" ")),
            &with_languages(command, &missing_topics),
        )?;
        for language in missing_topics {
            let graph = options.import_dir.join(format!("{language}-raw.json"));
            if !topics_match(
                &options.import_dir.join(format!("{language}-topics.json")),
                &graph,
                &dumps::file_sha256(&graph)?,
                &language,
                &model,
                censuses[&language],
            ) {
                return Err(format!(
                    "Inferenza dei temi incompleta per {language}; ripetere la pipeline"
                )
                .into());
            }
        }
    }
    // XML downloads have the same per-edition reuse guarantee as SQL/History.
    if options.collection_database.is_none() {
        let mut missing_content = Vec::new();
        for edition in &options.selected {
            let (language, database) = edition;
            let path = options
                .dump_root
                .join(database)
                .join(format!("content-{}.json", options.content_release));
            let outputs = read_json(&path)
                .ok()
                .and_then(|meta| fetched_outputs(&path, &meta).ok())
                .unwrap_or_default();
            let inputs = json!({"language":language,"database":database,"release":options.content_release,"dump_root":path_text(&options.dump_root)});
            let key = format!("content-fetch:{language}");
            let reason = state.reason(&key, &inputs, &outputs);
            if !outputs.is_empty() && reason == "verified_reuse" {
                state.save(&key, inputs, &outputs)?;
                steps.log(&format!("REUSE {language} XML: verified and unchanged"))?;
            } else {
                missing_content.push(language.clone());
            }
        }
        if !missing_content.is_empty() {
            steps.run(
                "current-content XML",
                &with_languages(content.clone(), &missing_content),
            )?;
        }
    }
    for (language, database) in &options.selected {
        let manifest = options
            .dump_root
            .join(database)
            .join(format!("content-{}.json", options.content_release));
        if options.collection_database.is_some() {
            let quality = options.import_dir.join(format!("{language}-quality.json"));
            let graph = options.import_dir.join(format!("{language}-raw.json"));
            let reusable=(||->PipelineResult<bool>{
                let inputs=json!({"graph_sha256":dumps::file_sha256(&graph)?,"manifest_sha256":dumps::file_sha256(&manifest)?,
                    "model_sha256":dumps::file_sha256(&options.root.join("config/quality.json"))?,"quality_revision_rule":"selected_official_xml_revision_v1"});
                Ok(state.reason(&format!("quality:{language}"),&inputs,std::slice::from_ref(&quality))=="verified_reuse")
            })().unwrap_or(false);
            if options.force
                || !reusable
                || (options.selected.len() > 1
                    && !content_checkpoint(options, &state, language, database, &manifest))
            {
                steps.run(
                    &format!("{language} current-content XML"),
                    &with_languages(content.clone(), std::slice::from_ref(language)),
                )?;
            }
        }
        let metadata = read_json(&manifest)?;
        if metadata["language"] != *language
            || metadata["database"] != *database
            || metadata["content_release"] != options.content_release
            || metadata["complete"] != true
        {
            return Err("Manifest del contenuto corrente non corrispondente".into());
        }
        let fetched = fetched_outputs(&manifest, &metadata)?;
        if fetched.iter().all(|p| p.is_file()) {
            state.save(&format!("content-fetch:{language}"),json!({"language":language,"database":database,"release":options.content_release,"dump_root":path_text(&options.dump_root)}),&fetched)?;
        }
        let graph = options.import_dir.join(format!("{language}-raw.json"));
        let quality = options.import_dir.join(format!("{language}-quality.json"));
        let inputs = json!({"graph_sha256":dumps::file_sha256(&graph)?,"manifest_sha256":dumps::file_sha256(&manifest)?,
            "model_sha256":dumps::file_sha256(&options.root.join("config/quality.json"))?,"quality_revision_rule":"selected_official_xml_revision_v1"});
        let key = format!("quality:{language}");
        let reason = state.reason(&key, &inputs, std::slice::from_ref(&quality));
        steps.log(&format!(
            "CHECKPOINT {language} quality: {}",
            checkpoint_message(if options.force { "forced" } else { reason })
        ))?;
        if !options.force && reason == "verified_reuse" {
            steps.log(&format!(
                "REUSE {language} quality: supplement verified and unchanged"
            ))?;
        } else {
            let command = arguments(
                "quality",
                &[
                    ("languages-file", path_text(&options.languages_file)),
                    ("content-release", options.content_release.clone()),
                    ("root", path_text(&options.dump_root)),
                    ("input-dir", path_text(&options.import_dir)),
                    ("output-dir", path_text(&options.import_dir)),
                    ("work-dir", path_text(&options.work_dir)),
                ],
            );
            steps.run(
                &format!("{language} quality"),
                &with_languages(command, std::slice::from_ref(language)),
            )?;
        }
        state.save(&key, inputs, std::slice::from_ref(&quality))?;
        if options.collection_database.is_some() && options.selected.len() == 1 {
            remove_downloads(&manifest, &metadata, &options.dump_root)?;
        }
    }
    let configured = crate::configured_languages(&read_json(&options.languages_file)?)?;
    let allowed = configured
        .iter()
        .map(|(l, _)| l.clone())
        .collect::<Vec<_>>();
    let (graphs, _) = dumps::comparison_collections(&graph_paths, &options.output_dir, &allowed)?;
    let mut selected: Vec<(String, String)> = Vec::new();
    let mut measures = BTreeMap::new();
    let mut histories = Vec::new();
    for graph in &graphs {
        let metadata = dumps::first_metadata(graph)?;
        let language = metadata["language"]
            .as_str()
            .ok_or("Lingua del grafo mancante")?;
        let database = crate::wiki_database(language, metadata["database"].as_str())?;
        manifests.insert(
            language.into(),
            metadata["dump_manifest_sha256"]
                .as_str()
                .ok_or("Identità del manifest mancante")?
                .into(),
        );
        let parent = graph.parent().ok_or("Directory del grafo mancante")?;
        let history = parent.join(format!("{language}-history.json"));
        let quality = parent.join(format!("{language}-quality.json"));
        let mut required = json!({"history":dumps::first_metadata(&history)?});
        if quality.is_file() {
            required["quality"] = dumps::first_metadata(&quality)?;
        }
        measures.insert(language.into(), required);
        histories.push(history);
        selected.push((language.into(), database));
    }
    selected.sort();
    steps.log(&format!(
        "EDITIONS in incremental comparison: {}",
        selected
            .iter()
            .map(|(l, _)| l.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    ))?;
    let rules = read_json(&options.root.join("config/categories.json"))?;
    let expected = PublicationInputs {
        selected: &selected,
        manifests: &manifests,
        model: &model,
        measures: &measures,
        rules: &rules,
    };
    if !options.force && current_publication(&options.output_dir, &expected, true) {
        steps.log("REUSE analysis: observations and measures are current")?;
        return Ok(());
    }
    if !options.force && current_publication(&options.output_dir, &expected, false) {
        for graph in &graphs {
            let meta = dumps::first_metadata(graph)?;
            let language = meta["language"].as_str().ok_or("Lingua mancante")?;
            let command = arguments(
                "refresh-measures",
                &[
                    ("languages-file", path_text(&options.languages_file)),
                    (
                        "input-dir",
                        path_text(graph.parent().ok_or("Directory input mancante")?),
                    ),
                    ("data-dir", path_text(&options.output_dir)),
                ],
            );
            steps.run(
                &format!("{language} measure refresh using the existing graph"),
                &with_languages(command, &[language.into()]),
            )?;
        }
    } else if selected.len() > 1 {
        let mut command = vec!["compare".into()];
        command.extend(graphs.iter().map(|p| path_text(p)));
        append_options(
            &mut command,
            &[
                ("languages-file", path_text(&options.languages_file)),
                ("output-dir", path_text(&options.output_dir)),
                ("work-dir", path_text(&options.work_dir)),
                (
                    "rules",
                    path_text(&options.root.join("config/categories.json")),
                ),
            ],
        );
        command.push("--histories".into());
        command.extend(histories.iter().map(|p| path_text(p)));
        steps.run("cross-wiki comparison", &command)?;
    } else {
        let language = &selected[0].0;
        let stem = format!(
            "{language}-{}-{}",
            options.sql_release, options.history_release
        );
        let plain = options.output_dir.join(format!("{stem}.json"));
        let output = if plain.exists() {
            let parent = graphs[0].parent().ok_or("Directory input mancante")?;
            let mut identity = json!({"graph":dumps::file_sha256(&graphs[0])?,"rules":rules,"orphan_rule":dumps::ORPHAN_RULE});
            for suffix in ["history", "quality", "topics"] {
                let file = parent.join(format!("{language}-{suffix}.json"));
                if file.is_file() {
                    identity[suffix] = json!(dumps::file_sha256(&file)?);
                }
            }
            let hash = dumps::canonical_json_sha256(&identity)?;
            options
                .output_dir
                .join(format!("{stem}-{}.json", &hash[..12]))
        } else {
            plain
        };
        let mut command = vec!["analyze".into(), path_text(&graphs[0])];
        append_options(
            &mut command,
            &[
                ("history", path_text(&histories[0])),
                ("output", path_text(&output)),
                ("work-dir", path_text(&options.work_dir)),
                (
                    "rules",
                    path_text(&options.root.join("config/categories.json")),
                ),
            ],
        );
        steps.run(&format!("{language} analysis"), &command)?;
    }
    if !current_publication(&options.output_dir, &expected, true) {
        return Err("Elaborazione terminata senza pubblicazione completa verificabile".into());
    }
    Ok(())
}
