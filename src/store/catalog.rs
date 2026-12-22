//! A read-only dashboard across disjoint, independently published collections.
//! Only summaries are pooled. Each editorial query keeps its original evidence.
use super::*;
use std::path::PathBuf;

#[derive(serde::Serialize, Deserialize)]
pub(super) struct Member {
    file: String,
    pub(super) hash: String,
    source: String,
    pub(super) languages: BTreeSet<String>,
}

pub(super) fn attach(db: &Connection) -> DumpResult<Vec<Member>> {
    let Some(encoded) = db
        .query_row(
            "SELECT data FROM publication WHERE key='editorial_catalog'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(Vec::new());
    };
    let members: Vec<Member> = serde_json::from_str(&encoded)?;
    if !(2..=10).contains(&members.len()) {
        return Err("Numero di raccolte non valido".into());
    }
    let parent = Path::new(db.path().ok_or("Percorso catalogo mancante")?)
        .parent()
        .ok_or("Directory catalogo mancante")?;
    let mut seen = BTreeSet::new();
    for (i, m) in members.iter().enumerate() {
        let path = parent.join(filename(&json!(m.file))?);
        if path.is_symlink()
            || path.extension().and_then(|e| e.to_str()) != Some("sqlite")
            || m.languages.is_empty()
            || !m.languages.iter().all(|l| seen.insert(l))
        {
            return Err("File o lingue del catalogo non validi".into());
        }
        let uri = immutable_uri(&path)?;
        db.execute(&format!("ATTACH DATABASE ? AS part{i}"), [uri.as_str()])?;
        let valid:bool=db.query_row(&format!("SELECT count(*)=3 FROM part{i}.publication WHERE
             (key='rule' AND data=?1) OR (key='integrity_sha256' AND data=?2) OR
             (key='identity' AND json_extract(data,'$.compact_for_editorial')=1 AND json_extract(data,'$.source_integrity_sha256')=?3)"),
             params![RULE,m.hash,m.source],|r|r.get(0))?;
        if !valid {
            return Err("Raccolta editoriale diversa da quella approvata".into());
        }
    }
    let view = |name: &str, select: &str| -> DumpResult<()> {
        let branches = (0..members.len())
            .map(|i| select.replace("part.", &format!("part{i}.")))
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        db.execute_batch(&format!("CREATE TEMP VIEW {name} AS {branches}"))?;
        Ok(())
    };
    for table in ["pages", "topics", "targets", "shortlists", "datasets"] {
        view(table, &format!("SELECT * FROM part.{table}"))?;
    }
    view("catalog_pages","SELECT p.*,t.count AS local_count FROM part.pages p LEFT JOIN part.targets t ON t.language=p.language AND t.id=p.id")?;
    Ok(members)
}

/// Build a new presentation index. Copies must live next to it, and full
/// censuses remain private. Fingerprint each page while it is being counted.
pub fn publish_editorial_catalog(
    inputs: &[(PathBuf, PathBuf)],
    destination: &Path,
) -> DumpResult<()> {
    let parent = destination.parent().ok_or("Percorso mancante")?;
    if !(2..=10).contains(&inputs.len())
        || destination.extension().and_then(|s| s.to_str()) != Some("sqlite")
    {
        return Err("Servono da due a dieci raccolte e un nuovo catalogo SQLite".into());
    }
    let _lock = publication::publication_lock(destination)?;
    if destination.symlink_metadata().is_ok() {
        return Err("Catalogo già esistente".into());
    }
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    let mut entries = Vec::new();
    let mut members = Vec::new();
    let mut names = BTreeSet::new();
    for (full, copy) in inputs {
        if copy.is_symlink()
            || copy.canonicalize()?.parent() != Some(parent.canonicalize()?.as_path())
        {
            return Err("La copia editoriale deve essere accanto al catalogo".into());
        }
        let db = Census::open_published(full)?;
        let compact = Census::open_published(copy)?;
        db.verify_metadata()?;
        compact.verify_metadata()?;
        let source = db.publication_hash()?;
        let id = compact.identity()?;
        if !compact.catalog.is_empty()
            || db.identity()?["compact_for_editorial"] == true
            || id["compact_for_editorial"] != true
            || id["source_integrity_sha256"] != source
        {
            return Err("La copia editoriale non corrisponde al censimento".into());
        }
        let file = copy
            .file_name()
            .and_then(|f| f.to_str())
            .ok_or("Nome copia non valido")?
            .to_owned();
        filename(&json!(file))?;
        let mut languages = BTreeSet::new();
        for entry in compact
            .manifest()?
            .as_array()
            .ok_or("Manifest mancante")?
            .iter()
            .filter(|e| e["kind"] != "aggregate")
        {
            let lang = entry["language"].as_str().ok_or("Lingua mancante")?;
            let (meta, count) = db.meta(lang)?;
            let (cm, cc) = compact.meta(lang)?;
            if meta != cm
                || count != cc
                || entry["explorers"] != false
                || !languages.insert(lang.to_owned())
            {
                return Err("Edizione incompleta o diversa dalla sorgente".into());
            }
            for key in [
                "file",
                "summary_file",
                "connections_metadata_file",
                "profile_topics_dir",
                "cards_dir",
                "connections_dir",
            ] {
                if !names.insert(filename(&entry[key])?.to_owned()) {
                    return Err("Risorsa duplicata".into());
                }
            }
            members.push(
                json!({"language":lang,"metadata":meta,"file":entry["file"],"page_count":count}),
            );
            entries.push(entry.clone());
        }
        if db.db.query_row("SELECT count(*) FROM datasets", [], |r| {
            r.get::<_, usize>(0)
        })? != languages.len()
        {
            return Err("Edizioni mancanti".into());
        }
        parts.push(Member {
            file,
            source,
            hash: compact.publication_hash()?,
            languages,
        });
        sources.push((db, compact));
    }
    let mut index = dumps::aggregate_index(&members)?;
    index["metadata"]["comparison_coverage"] = json!("partial");
    let (meta, historical) = dumps::aggregate_summary_metadata(&members, &index["metadata"], true)?;
    let mut summary = crate::dashboard::SummaryAccumulator::new("all".to_owned(), true, historical);
    let mut counts = std::collections::BTreeMap::new();
    for ((db, compact), member) in sources.iter().zip(&parts) {
        compact.verify()?;
        let hash = fingerprint_with_pages(&db.db, "main", |row| {
            let lang = row.get_ref("language")?.as_str()?;
            let page = decode_page(
                row.get("data")?,
                row.get("id")?,
                row.get("title")?,
                row.get("orphan")?,
            )?;
            summary.add_observation(&page, Some(lang))?;
            *counts.entry(lang.to_owned()).or_insert(0u64) += 1;
            if summary.len() % 500000 == 0 {
                eprintln!("{} pagine", summary.len())
            }
            Ok(())
        })?;
        if hash != member.source {
            return Err("Checksum del censimento non valido".into());
        }
    }
    for m in &members {
        if m["page_count"].as_u64()
            != Some(
                counts
                    .remove(m["language"].as_str().unwrap())
                    .unwrap_or_default(),
            )
        {
            return Err("Popolazione incompleta".into());
        }
    }
    if !counts.is_empty() {
        return Err("Lingue inattese".into());
    }
    let total = summary.len();
    let mut reports: Value = serde_json::from_str(&summary.finish()?)?;
    drop(summary);
    reports
        .as_object_mut()
        .ok_or("Report mancante")?
        .remove("creators");
    reports["categories"]
        .as_array_mut()
        .ok_or("Categorie mancanti")?
        .truncate(20);
    let identity = json!({"compact_for_editorial":true,"source":"editorial_catalog_v1","comparison_coverage":"partial"});
    let tag = dumps::canonical_json_sha256(&json!(parts))?;
    let file = format!("all-{tag}.json");
    let report = format!("all-{tag}-summary.json");
    entries.sort_by(|a, b| a["language"].as_str().cmp(&b["language"].as_str()));
    entries.push(json!({"kind":"aggregate","language":"all","date":meta["finished_at"],"demo":meta["demo"],"file":file,"summary_file":report,"storage":RULE,"explorers":false}));
    let mut summary = json!({"format":"dashboard_summary_v1","histogram_rule":"shared_p2_p98_tails_v1","measures_rule":meta["measures_rule"],"metadata":meta,"census_page_count":total,"sources":parts,"article_preview":[]});
    summary["reports"] = reports;
    let temp = parent.join(format!(".catalog-{}.sqlite", crate::runtime::unique_id()));
    File::create_new(&temp)?;
    let result = (|| -> DumpResult<()> {
        let mut db = Connection::open(&temp)?;
        db.execute_batch(publication::COLLECTION_SCHEMA)?;
        let tx = db.transaction()?;
        for (_, compact) in &sources {
            for entry in compact
                .manifest()?
                .as_array()
                .ok_or("Manifest mancante")?
                .iter()
                .filter(|e| e["kind"] != "aggregate")
            {
                for key in ["summary_file", "connections_metadata_file"] {
                    let path = filename(&entry[key])?;
                    let data: String = compact.db.query_row(
                        "SELECT data FROM documents WHERE path=?",
                        [path],
                        |r| r.get(0),
                    )?;
                    tx.execute("INSERT INTO documents VALUES(?,?)", params![path, data])?;
                }
            }
        }
        for (path, data) in [
            (file, index),
            (report, summary),
            ("manifest.json".into(), Value::Array(entries)),
        ] {
            tx.execute(
                "INSERT INTO documents VALUES(?,?)",
                params![path, encode(&data)?],
            )?;
        }
        for (key, value) in [
            ("identity", encode(&identity)?),
            ("rule", RULE.to_owned()),
            ("editorial_catalog", serde_json::to_string(&parts)?),
        ] {
            tx.execute("INSERT INTO publication VALUES(?,?)", [key, &value])?;
        }
        tx.commit()?;
        db.execute(
            "INSERT INTO publication VALUES('integrity_sha256',?)",
            [fingerprint(&db)?],
        )?;
        publication::verify_and_close(db)?;
        Census::open_published(&temp)?.verify_metadata()?;
        publication::install_collection(&temp, destination, parent)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}
