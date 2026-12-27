#[cfg(feature = "cli")]
use super::analysis::source_excluded;
use super::DumpResult;
#[cfg(feature = "cli")]
use super::{
    analyze_memory_graph, export_directory, file_signature, first_metadata, resolved_path,
    visit_ordered_json, write_atomic, AnalysisOptions,
};

#[cfg(feature = "cli")]
pub(super) const COMPARISON_RULE: &str = "cross_language_eligible_incoming_v2";

#[cfg(feature = "cli")]
pub(super) const EDGE_INDEX: &str =
    "CREATE UNIQUE INDEX IF NOT EXISTS edges_by_target ON edges(language,target,source)";

#[cfg(feature = "cli")]
const MATCH_SCHEMA: &str = "
        CREATE TABLE candidates(language TEXT, id INTEGER, status TEXT, candidate_count INTEGER, data TEXT,
            PRIMARY KEY(language,id)) WITHOUT ROWID;
        CREATE TABLE comparison_metadata(language TEXT PRIMARY KEY, metadata TEXT);
        CREATE TABLE comparison_pairs(language TEXT, reference TEXT, local_identity TEXT,
            reference_identity TEXT, PRIMARY KEY(language,reference)) WITHOUT ROWID;
        CREATE TABLE comparison_matches(language TEXT, reference TEXT, target INTEGER, source INTEGER,
            reference_source INTEGER, reference_target INTEGER,
            PRIMARY KEY(language,reference,target,source)) WITHOUT ROWID;
        CREATE INDEX matches_by_target ON comparison_matches(language,target,source,reference);";

/// Create the same normalized on-disk comparison indices used by the frozen
/// implementation. Complete ordered pairs include pairs with no evidence.
#[cfg(feature = "cli")]
pub fn comparison_schema(connection: &rusqlite::Connection) -> DumpResult<()> {
    connection.execute_batch(
        "PRAGMA cache_size=-8192; PRAGMA temp_store=FILE;
        CREATE TABLE wikis(language TEXT PRIMARY KEY, metadata TEXT, page_count INTEGER);
        CREATE TABLE pages(language TEXT, id INTEGER, position INTEGER, item TEXT, title TEXT,
            incoming INTEGER, outgoing INTEGER, orphan INTEGER,
            target_eligible INTEGER, source_eligible INTEGER, data TEXT,
            PRIMARY KEY(language,id)) WITHOUT ROWID;
        CREATE INDEX pages_by_position ON pages(language,position);
        CREATE TABLE items(language TEXT, item TEXT, id INTEGER,
            PRIMARY KEY(language,item), UNIQUE(language,id)) WITHOUT ROWID;
        CREATE INDEX items_by_item ON items(item,language,id);
        CREATE TABLE ambiguous(language TEXT, item TEXT, PRIMARY KEY(language,item)) WITHOUT ROWID;
        CREATE TABLE edges(language TEXT, target INTEGER, source INTEGER);
        CREATE TABLE comparison_inputs(language TEXT PRIMARY KEY, graph_identity TEXT,
            analysis_identity TEXT, sources TEXT);",
    )?;
    connection.execute_batch(MATCH_SCHEMA)?;
    Ok(())
}

#[cfg(feature = "cli")]
pub(super) fn approved_graph(meta: &serde_json::Value, items: bool) -> DumpResult<()> {
    let language = meta["language"].as_str().ok_or("Lingua mancante")?;
    let database = crate::wiki_database(language, meta["database"].as_str())?;
    if meta["complete"] != true
        || (meta["demo"] != true
            && (meta["source"] != format!("Wikimedia SQL dumps / {database}")
                || !meta["sql_release"].as_str().is_some_and(|s| {
                    s.len() == 8 && s.starts_with("20") && s.bytes().all(|b| b.is_ascii_digit())
                })
                || !meta["dump_manifest_sha256"].as_str().is_some_and(|s| {
                    s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })))
    {
        return Err("Servono esclusivamente censimenti SQL completi verificati".into());
    }
    if items
        && meta["item_mapping"]
            != serde_json::json!({"source":"page_props.wikibase_item","complete":true})
    {
        return Err("Identificativi interlingua non raccolti".into());
    }
    Ok(())
}

/// Stage one edition's observations and only its QID-eligible resolved edges.
/// Large SQL graphs retain no full adjacency and release their indices before
/// the next edition. Scientific degrees still count every article and edge.
#[cfg(feature = "cli")]
pub fn stage_comparison_graph(
    raw: &std::path::Path,
    connection: &mut rusqlite::Connection,
    options: &AnalysisOptions<'_>,
) -> DumpResult<()> {
    crate::runtime::phase("comparison.graph_index", || {
        crate::runtime::check_cancelled()?;
        use rusqlite::params;
        use serde_json::{json, Value};
        use std::io::{BufReader, BufWriter, Write};
        if !(1..=512).contains(&options.batch_size) {
            return Err("Dimensione blocco non valida".into());
        }
        let signature = file_signature(raw)?;
        let meta = first_metadata(raw)?;
        approved_graph(&meta, true)?;
        let language = meta["language"].as_str().ok_or("Lingua mancante")?;
        let bounded = meta["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("Wikimedia SQL dumps / "))
            && (meta["dump_manifest"].is_string() || signature.0 >= 128 * 1024 * 1024);
        let read = |p: &std::path::Path| -> DumpResult<Value> {
            Ok(serde_json::from_reader(BufReader::new(
                std::fs::File::open(p)?,
            ))?)
        };
        let (prepared, _) = export_directory(&std::env::temp_dir())?;
        let canonical = prepared.path.join("analysis.json");
        let transaction = connection.transaction()?;
        let mut degrees = None;
        let graph = if bounded {
            // Backpressure keeps only a few edge batches in flight. If either
            // side fails, the worker exits and all rows roll back together.
            degrees = Some(std::thread::scope(|scope| -> DumpResult<_> {
                let (send, receive) = std::sync::mpsc::sync_channel(2);
                let tracing = crate::runtime::child_trace_settings();
                let path = &canonical;
                let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
                    crate::runtime::with_tracing(tracing, || {
                        super::analysis::analyze_sql(raw, path, options, Some(send))
                    })
                })?;
                // Reuse a single language binding and stay below SQLite's
                // historical 999-variable limit even for very large fanouts.
                const BLOCK: usize = 256;
                let values = (0..BLOCK)
                    .map(|i| format!("(?1,?{},?{})", 2 * i + 2, 2 * i + 3))
                    .collect::<Vec<_>>()
                    .join(",");
                let mut bulk =
                    transaction.prepare(&format!("INSERT INTO edges VALUES {values}"))?;
                let mut insert = transaction.prepare("INSERT INTO edges VALUES(?,?,?)")?;
                for batch in receive {
                    crate::runtime::check_cancelled()?;
                    let mut groups = batch.chunks_exact(BLOCK);
                    for group in &mut groups {
                        bulk.raw_bind_parameter(1, language)?;
                        for (i, (target, source)) in group.iter().enumerate() {
                            bulk.raw_bind_parameter(2 * i + 2, target)?;
                            bulk.raw_bind_parameter(2 * i + 3, source)?;
                        }
                        bulk.raw_execute()?;
                    }
                    for (target, source) in groups.remainder() {
                        insert.execute(params![language, target, source])?;
                    }
                }
                Ok(worker.join().map_err(|_| "Analisi SQL interrotta")??.1)
            })?);
            None
        } else {
            let graph = read(raw)?;
            let history = options.history.map(read).transpose()?;
            let quality = options.quality.map(read).transpose()?;
            let topics = options.topics.map(read).transpose()?;
            let result = analyze_memory_graph(
                &graph,
                options.rules,
                history.as_ref(),
                quality.as_ref(),
                topics.as_ref(),
                false,
            )?;
            write_atomic(&canonical, |file| {
                let mut writer = BufWriter::new(file);
                serde_json::to_writer(&mut writer, &result)?;
                writer.flush()?;
                Ok(())
            })?;
            Some(graph)
        };
        let mut count = 0usize;
        let mut insert = transaction.prepare("INSERT INTO pages VALUES(?,?,?,?,?,?,?,?,?,?,?)")?;
        let mut metadata = None;
        visit_ordered_json(
            BufReader::new(std::fs::File::open(&canonical)?),
            false,
            false,
            &mut |section, _, record| {
                if section == "metadata" {
                    metadata = Some(record);
                } else {
                    let id = record["page_id"]
                        .as_i64()
                        .filter(|id| *id > 0)
                        .ok_or("ID pagina non valido")?;
                    let incoming = record["in_degree"]
                        .as_u64()
                        .ok_or("Grado entrante mancante")?;
                    let outgoing = record["out_degree"]
                        .as_u64()
                        .ok_or("Grado uscente mancante")?;
                    let exclusions = record["orphan_tag_exclusions"].as_array();
                    let kinds = exclusions
                        .iter()
                        .flat_map(|values| values.iter())
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>();
                    insert.execute(params![
                        language,
                        id,
                        count,
                        record["wikibase_item"].as_str(),
                        record["title"].as_str().ok_or("Titolo mancante")?,
                        incoming,
                        outgoing,
                        record["orphan"].as_bool().ok_or("Stato orfana mancante")?,
                        kinds.is_empty(),
                        !source_excluded(&kinds),
                        serde_json::to_string(&record)?
                    ])?;
                    count += 1;
                }
                Ok(())
            },
        )?;
        drop(insert);
        transaction.execute(
            "INSERT INTO wikis VALUES(?,?,?)",
            params![
                language,
                serde_json::to_string(&metadata.ok_or("Metadati mancanti")?)?,
                count
            ],
        )?;
        let mut query = transaction
            .prepare("SELECT id,title,item FROM pages WHERE language=? ORDER BY position")?;
        let records = query
            .query_map([language], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(query);
        let ids = records.iter().map(|r| r.0).collect::<Vec<_>>();
        let (mapping, ambiguous) =
            crate::unique_items(&records.iter().map(|r| r.2.clone()).collect::<Vec<_>>());
        let mut insert_item = transaction.prepare("INSERT INTO items VALUES(?,?,?)")?;
        for (item, position) in &mapping {
            insert_item.execute(params![language, item, ids[*position]])?;
        }
        drop(insert_item);
        let mut insert_ambiguous = transaction.prepare("INSERT INTO ambiguous VALUES(?,?)")?;
        for item in ambiguous {
            insert_ambiguous.execute(params![language, item])?;
        }
        drop(insert_ambiguous);
        let (incoming, outgoing) = if let Some(degrees) = degrees {
            if degrees.ids != ids {
                return Err("Ordine del censimento cambiato".into());
            }
            (degrees.incoming, degrees.outgoing)
        } else {
            let graph = graph.as_ref().ok_or("Grafo mancante")?;
            let redirects =
                serde_json::from_value(graph.get("redirects").cloned().unwrap_or(json!({})))?;
            let mut accumulator = crate::GraphAccumulator::new(
                records.into_iter().map(|r| r.1).collect(),
                redirects,
                Some(mapping.into_values().collect()),
            )?;
            let mut insert = transaction.prepare("INSERT INTO edges VALUES(?,?,?)")?;
            let mut position = 0;
            for batch in graph["pages"]
                .as_array()
                .ok_or("Pagine mancanti")?
                .chunks(options.batch_size)
            {
                let mut links = Vec::with_capacity(batch.len());
                for page in batch {
                    let id = page["page_id"].as_i64().ok_or("ID mancante")?;
                    if ids.get(position) != Some(&id) {
                        return Err("Ordine del censimento cambiato".into());
                    }
                    position += 1;
                    links.push(serde_json::from_value(
                        page.get("links").cloned().unwrap_or(json!([])),
                    )?);
                }
                for (target, source) in accumulator.add_batch_edges(links)? {
                    insert.execute(params![language, ids[target], ids[source]])?;
                }
            }
            let (incoming, outgoing, _) = accumulator.finish()?;
            (incoming, outgoing)
        };
        let mut query = transaction
            .prepare("SELECT id,incoming,outgoing FROM pages WHERE language=? ORDER BY position")?;
        let mut rows = query.query([language])?;
        for ((id, i), o) in ids.iter().zip(incoming).zip(outgoing) {
            let row = rows.next()?.ok_or("Censimento incompleto")?;
            if row.get::<_, i64>(0)? != *id
                || row.get::<_, u64>(1)? != i
                || row.get::<_, u64>(2)? != o
            {
                return Err("Gradi del grafo incoerenti".into());
            }
        }
        if ids.len() != count || file_signature(raw)? != signature {
            return Err("Grafo incompleto o modificato".into());
        }
        drop(rows);
        drop(query);
        transaction.commit()?;
        Ok(())
    })
}

#[cfg(feature = "cli")]
pub(super) fn comparison_edge_query(ids: &str, references: &str) -> String {
    format!(
        "SELECT p.id,lp.id,ti.language,bp.id,bt.id
        FROM pages p
        CROSS JOIN items ti ON ti.item=p.item AND ti.language!=p.language
        CROSS JOIN edges e ON e.language=ti.language AND e.target=ti.id
        CROSS JOIN items si ON si.language=e.language AND si.id=e.source
        CROSS JOIN items li ON li.language=p.language AND li.item=si.item
        CROSS JOIN pages lp ON lp.language=li.language AND lp.id=li.id
        CROSS JOIN pages bp ON bp.language=si.language AND bp.id=si.id
        CROSS JOIN pages bt ON bt.language=ti.language AND bt.id=ti.id
        WHERE p.language=? AND p.id IN ({ids}) AND li.id!=p.id
          AND lp.source_eligible=1 AND bp.source_eligible=1 AND bt.target_eligible=1 {references}"
    )
}

#[cfg(feature = "cli")]
pub(super) fn comparison_blocks(
    connection: &rusqlite::Connection,
    language: &str,
    range: (i64, i64),
    eligible_only: bool,
    mut consume: impl FnMut(&[i64]) -> DumpResult<usize>,
) -> DumpResult<()> {
    let sql = if eligible_only {
        "SELECT p.id FROM pages p JOIN items i ON i.language=p.language AND i.id=p.id WHERE p.language=? AND p.orphan=1 AND p.id>? AND p.id<=? ORDER BY p.id LIMIT ?"
    } else {
        "SELECT id FROM pages WHERE language=? AND orphan=1 AND id>? AND id<=? ORDER BY id LIMIT ?"
    };
    let mut query = connection.prepare(sql)?;
    let mut after = range.0;
    let mut size = 512usize;
    loop {
        crate::runtime::check_cancelled()?;
        let ids = query
            .query_map(rusqlite::params![language, after, range.1, size], |r| {
                r.get::<_, i64>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let Some(last) = ids.last() else { break };
        let rows = crate::runtime::phase("comparison.block", || -> DumpResult<usize> {
            crate::runtime::phase_tag("language", serde_json::json!(language));
            let rows = consume(&ids)?;
            crate::runtime::phase_counts(Some(rows as u64), None);
            Ok(rows)
        })?;
        size = (ids.len().saturating_mul(8192) / rows.max(1)).clamp(1, 512);
        after = *last;
    }
    Ok(())
}

/// Compute only missing ordered pairs, then stream sorted evidence into one
/// final target record. No target, candidate or reference edge is truncated.
#[cfg(feature = "cli")]
pub fn match_comparison(connection: &mut rusqlite::Connection) -> DumpResult<()> {
    match_staged(connection, 1, 8192)
}

/// Match staged graphs with a shared cache budget and private worker files.
/// The caller must exclusively own the unpublished database and discard any
/// failed merge. Only use a file-backed database with multiple workers.
#[cfg(feature = "cli")]
pub fn match_staged(
    connection: &mut rusqlite::Connection,
    workers: usize,
    cache_kib: u64,
) -> DumpResult<()> {
    crate::runtime::phase("comparison.match", || {
        crate::runtime::check_cancelled()?;
        use serde_json::{json, Value};
        use std::collections::BTreeMap;
        connection.execute_batch(EDGE_INDEX)?;
        let wikis = connection
            .prepare("SELECT language,metadata,page_count FROM wikis ORDER BY language")?
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, usize>(2)?,
                ))
            })?
            .map(|r| {
                let (lang, meta, count) = r?;
                Ok((lang, serde_json::from_str::<Value>(&meta)?, count))
            })
            .collect::<DumpResult<Vec<_>>>()?;
        if wikis.len() < 2
            || wikis
                .iter()
                .any(|(_, m, _)| (m["demo"] == true) != (wikis[0].1["demo"] == true))
        {
            return Err("Servono almeno due censimenti omogenei di lingue diverse".into());
        }
        let identities = connection
            .prepare("SELECT language,graph_identity FROM comparison_inputs ORDER BY language")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        if identities.len() != wikis.len()
            || wikis.iter().any(|(l, _, _)| !identities.contains_key(l))
        {
            return Err("Identità della cache incomplete".into());
        }
        let provenance = wikis
            .iter()
            .map(|(_, m, _)| {
                [
                    "language",
                    "source",
                    "started_at",
                    "finished_at",
                    "input_sha256",
                ]
                .map(|k| (k.to_owned(), m[k].clone()))
                .into_iter()
                .collect::<serde_json::Map<_, _>>()
            })
            .collect::<Vec<_>>();
        let counts = |table: &str| -> DumpResult<Value> {
            Ok(wikis
                .iter()
                .map(|(l, _, _)| {
                    Ok((
                        l.clone(),
                        json!(connection.query_row(
                            &format!("SELECT COUNT(*) FROM {table} WHERE language=?"),
                            [l],
                            |r| r.get::<_, u64>(0)
                        )?),
                    ))
                })
                .collect::<DumpResult<serde_json::Map<_, _>>>()?
                .into())
        };
        let mapped = counts("items")?;
        let ambiguous = counts("ambiguous")?;
        let plan = MatchPlan {
            wikis,
            identities,
            provenance,
            mapped,
            ambiguous,
        };
        // A completed target edition can read its prior evidence directly.
        // Partial or stale reference sets still need the incremental writer.
        let mut complete = std::collections::BTreeSet::new();
        let mut parallel = workers > 1;
        if parallel {
            let mut query = connection.prepare(
                "SELECT language,reference,local_identity,reference_identity FROM comparison_pairs",
            )?;
            let mut rows = query.query([])?;
            let mut counts = BTreeMap::<String, usize>::new();
            while let Some(row) = rows.next()? {
                let language = row.get::<_, String>(0)?;
                let reference = row.get::<_, String>(1)?;
                parallel &= language != reference
                    && plan.identities.get(&language) == Some(&row.get(2)?)
                    && plan.identities.get(&reference) == Some(&row.get(3)?);
                *counts.entry(language).or_default() += 1;
            }
            for (language, count) in counts {
                parallel &= count == plan.wikis.len() - 1;
                complete.insert(language);
            }
        }
        if !parallel {
            return plan.process(
                connection,
                &plan
                    .identities
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                (0, i64::MAX),
                MatchSource::Incremental,
            );
        }

        let graph = connection
            .path()
            .filter(|p| !p.is_empty())
            .ok_or("Percorso staging mancante")?
            .to_owned();
        let (scratch, _) = export_directory(&std::env::temp_dir())?;
        connection.execute_batch("PRAGMA shrink_memory")?;
        // A page also contains its full observation JSON. Share one narrow
        // read-only copy of matching columns across all worker connections
        // instead of caching the large observation B-tree in every worker.
        let lookup = scratch.path.join("lookup.sqlite");
        let lookup = lookup.to_str().ok_or("Percorso non valido")?;
        let mut index = rusqlite::Connection::open(lookup)?;
        index.execute("ATTACH DATABASE ? AS graph", [&graph])?;
        index.execute_batch(
            "CREATE TABLE pages(language TEXT, id INTEGER, item TEXT, title TEXT,
                incoming INTEGER, outgoing INTEGER, orphan INTEGER,
                target_eligible INTEGER, source_eligible INTEGER,
                PRIMARY KEY(language,id)) WITHOUT ROWID;",
        )?;
        let tx = index.transaction()?;
        tx.execute_batch(
            "INSERT INTO main.pages
             SELECT language,id,item,title,incoming,outgoing,orphan,target_eligible,source_eligible
             FROM graph.pages ORDER BY language,id;
             CREATE INDEX orphan_ids ON pages(language,id) WHERE orphan=1;",
        )?;
        tx.commit()?;
        // Derive non-overlapping ranges from real orphan IDs, not page counts
        // or assumed ID density. Keep only the boundaries, never the evidence.
        let mut jobs = Vec::new();
        let mut ordered = plan.wikis.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|wiki| std::cmp::Reverse(wiki.2));
        for (language, _, count) in ordered {
            let source = if complete.contains(language) {
                MatchSource::Completed
            } else {
                MatchSource::Fresh
            };
            let mut after = 0;
            if *count > 2048 {
                let mut stmt = index.prepare(
                    "SELECT id FROM pages WHERE language=? AND orphan=1 AND id>0 ORDER BY id",
                )?;
                let mut rows = stmt.query([language])?;
                let mut n = 0;
                while let Some(row) = rows.next()? {
                    n += 1;
                    if n == 1024 {
                        let last = row.get(0)?;
                        jobs.push((language.as_str(), (after, last), source));
                        after = last;
                        n = 0;
                    }
                }
            }
            jobs.push((language.as_str(), (after, i64::MAX), source));
        }
        index.close().map_err(|(_, e)| e)?;
        let workers = workers.min(jobs.len());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let kib = (cache_kib / workers as u64).saturating_sub(8192).max(8192);
        let parts = std::thread::scope(|scope| -> DumpResult<Vec<_>> {
            let mut tasks = Vec::new();
            for i in 0..workers {
                let (jobs, next) = (&jobs, &next);
                let path = scratch.path.join(format!("{i}.sqlite"));
                let (graph, plan) = (&graph, &plan);
                let tracing = crate::runtime::child_trace_settings();
                tasks.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                    crate::runtime::with_tracing(tracing, || -> DumpResult<_> {
                        let mut db = rusqlite::Connection::open(&path)?;
                        db.execute_batch(MATCH_SCHEMA)?;
                        // SQLite resolves unqualified pages in attachment order.
                        db.execute("ATTACH DATABASE ? AS lookup", [lookup])?;
                        db.execute("ATTACH DATABASE ? AS graph", [graph])?;
                        db.execute_batch(&format!(
                            "PRAGMA temp_store=FILE; PRAGMA graph.cache_size=-{kib};
                             PRAGMA lookup.mmap_size=2147418112; PRAGMA main.cache_size=-8192"
                        ))?;
                        while let Some(&(language, range, source)) =
                            jobs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                        {
                            crate::runtime::check_cancelled()?;
                            plan.process(&mut db, &[language], range, source)?;
                        }
                        db.close().map_err(|(_, e)| e)?;
                        Ok(path)
                    })
                })?);
            }
            tasks
                .into_iter()
                .map(|t| t.join().map_err(|_| "Confronto interrotto")?)
                .collect()
        })?;
        // Never merge while another connection is reading the graph. The
        // staging file is discarded on any failure before manifest publication.
        connection.execute_batch("DELETE FROM candidates; DELETE FROM comparison_metadata")?;
        for path in parts {
            crate::runtime::check_cancelled()?;
            connection.execute(
                "ATTACH DATABASE ? AS part",
                [path.to_str().ok_or("Percorso non valido")?],
            )?;
            let tx = connection.transaction()?;
            tx.execute_batch(
                "INSERT INTO main.comparison_matches SELECT * FROM part.comparison_matches;
                INSERT INTO main.candidates SELECT * FROM part.candidates;
                INSERT INTO main.comparison_metadata SELECT * FROM part.comparison_metadata;
                INSERT INTO main.comparison_pairs SELECT * FROM part.comparison_pairs;",
            )?;
            tx.commit()?;
            connection.execute_batch("DETACH DATABASE part")?;
            std::fs::remove_file(path)?;
        }
        Ok(())
    })
}

#[cfg(feature = "cli")]
#[derive(Clone, Copy)]
enum MatchSource {
    Incremental,
    Fresh,
    Completed,
}

#[cfg(feature = "cli")]
struct MatchPlan {
    wikis: Vec<(String, serde_json::Value, usize)>,
    identities: std::collections::BTreeMap<String, String>,
    provenance: Vec<serde_json::Map<String, serde_json::Value>>,
    mapped: serde_json::Value,
    ambiguous: serde_json::Value,
}

// Keep fields in canonical JSON key order. Move each edge directly into the
// final target record instead of cloning maps of strings and JSON values.
#[cfg(feature = "cli")]
#[derive(serde::Serialize)]
struct MatchEvidence {
    language: String,
    source_page_id: i64,
    source_title: String,
    target_page_id: i64,
    target_title: String,
}

#[cfg(feature = "cli")]
#[derive(serde::Serialize)]
struct MatchCandidate {
    dead_end: bool,
    evidence: Vec<MatchEvidence>,
    out_degree: u64,
    page_id: i64,
    title: String,
}

#[cfg(feature = "cli")]
#[derive(serde::Serialize)]
struct MatchRecord<'a> {
    candidate_count: Option<usize>,
    candidates: Vec<MatchCandidate>,
    counterparts: Vec<serde_json::Value>,
    status: &'a str,
}

#[cfg(feature = "cli")]
impl MatchPlan {
    fn process(
        &self,
        connection: &mut rusqlite::Connection,
        selected: &[&str],
        range: (i64, i64),
        source: MatchSource,
    ) -> DumpResult<()> {
        use rusqlite::params;
        use serde_json::{json, Value};
        use std::collections::BTreeMap;
        let Self {
            wikis,
            identities,
            provenance,
            mapped,
            ambiguous,
        } = self;
        let shard = !matches!(source, MatchSource::Incremental);
        for &language in selected {
            if matches!(source, MatchSource::Completed) {
                continue;
            }
            let identity = &identities[language];
            let references = if shard {
                identities
                    .keys()
                    .map(String::as_str)
                    .filter(|other| *other != language)
                    .collect::<Vec<_>>()
            } else {
                let mut saved_query = connection.prepare_cached(
                    "SELECT reference,reference_identity FROM comparison_pairs
                     WHERE language=? AND local_identity=?",
                )?;
                let saved = saved_query
                    .query_map(params![language, identity], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<Result<BTreeMap<_, _>, _>>()?;
                identities
                    .iter()
                    .filter(|(other, reference)| {
                        *other != language && saved.get(*other) != Some(*reference)
                    })
                    .map(|(other, _)| other.as_str())
                    .collect::<Vec<_>>()
            };
            if references.is_empty() {
                continue;
            }
            let transaction = connection.transaction()?;
            if !shard {
                let mut delete_matches = transaction
                    .prepare("DELETE FROM comparison_matches WHERE language=? AND reference=?")?;
                let mut delete_pairs = transaction
                    .prepare("DELETE FROM comparison_pairs WHERE language=? AND reference=?")?;
                for other in &references {
                    delete_matches.execute(params![language, other])?;
                    delete_pairs.execute(params![language, other])?;
                }
                drop(delete_matches);
                drop(delete_pairs);
            }
            let placeholders = std::iter::repeat_n("?", references.len())
                .collect::<Vec<_>>()
                .join(",");
            let filter = format!(" AND ti.language IN ({placeholders})");
            let bindings = std::iter::once(language)
                .chain(references.iter().copied())
                .collect::<Vec<_>>();
            let mut insert =
                transaction.prepare("INSERT INTO comparison_matches VALUES(?,?,?,?,?,?)")?;
            comparison_blocks(&transaction, language, range, true, |ids| {
                let ids = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                let mut query = transaction.prepare(&comparison_edge_query(&ids, &filter))?;
                let mut rows = query.query(rusqlite::params_from_iter(bindings.iter()))?;
                let mut count = 0;
                while let Some(row) = rows.next()? {
                    insert.execute(params![
                        language,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?
                    ])?;
                    count += 1;
                }
                Ok(count)
            })?;
            drop(insert);
            if range.0 == 0 {
                let mut insert_pair =
                    transaction.prepare("INSERT INTO comparison_pairs VALUES(?,?,?,?)")?;
                for other in references {
                    insert_pair.execute(params![language, other, identity, identities[other]])?;
                }
            }
            transaction.commit()?;
        }
        let transaction = connection.transaction()?;
        if !shard {
            transaction.execute_batch("DELETE FROM candidates;DELETE FROM comparison_metadata")?;
        }
        let matches = if matches!(source, MatchSource::Completed) {
            "graph.comparison_matches"
        } else {
            "comparison_matches"
        };
        for (language, mut metadata, _) in wikis
            .iter()
            .filter(|w| selected.contains(&w.0.as_str()))
            .cloned()
        {
            comparison_blocks(&transaction, &language, range, false, |block| {
                let ids = block
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let mut prepared = BTreeMap::<i64, (&str, Vec<Value>)>::new();
                let mut query=transaction.prepare(&format!("SELECT p.id,i.id,a.item FROM pages p LEFT JOIN items i ON i.language=p.language AND i.item=p.item LEFT JOIN ambiguous a ON a.language=p.language AND a.item=p.item WHERE p.language=? AND p.id IN ({ids})"))?;
                let mut rows = query.query([&language])?;
                while let Some(r) = rows.next()? {
                    prepared.insert(
                        r.get(0)?,
                        (
                            if r.get::<_, Option<String>>(2)?.is_some() {
                                "ambiguous_item"
                            } else if r.get::<_, Option<i64>>(1)?.is_none() {
                                "missing_item"
                            } else {
                                "compared"
                            },
                            Vec::new(),
                        ),
                    );
                }
                let mut query=transaction.prepare(&format!("SELECT p.id,w.language,cp.id,cp.title,cp.incoming,a.item,cp.target_eligible FROM pages p JOIN items local ON local.language=p.language AND local.item=p.item CROSS JOIN wikis w LEFT JOIN items i ON i.language=w.language AND i.item=p.item LEFT JOIN pages cp ON cp.language=i.language AND cp.id=i.id LEFT JOIN ambiguous a ON a.language=w.language AND a.item=p.item WHERE p.language=? AND p.id IN ({ids}) AND w.language!=? ORDER BY p.id,w.language"))?;
                let mut rows = query.query(params![language, language])?;
                while let Some(r) = rows.next()? {
                    let other = r.get::<_, String>(1)?;
                    let counterpart = if let Some(id) = r.get::<_, Option<i64>>(2)? {
                        let incoming = r.get::<_, u64>(4)?;
                        let status = match (r.get::<_, bool>(6)?, incoming) {
                            (false, _) => "excluded_page_type",
                            (true, 0) => "orphan",
                            (true, _) => "non_orphan",
                        };
                        json!({"language":other,"status":status,"page_id":id,"title":r.get::<_,String>(3)?,"in_degree":incoming})
                    } else {
                        json!({"language":other,"status":if r.get::<_,Option<String>>(5)?.is_some(){"ambiguous_item"}else{"missing_counterpart"}})
                    };
                    prepared
                        .get_mut(&r.get::<_, i64>(0)?)
                        .ok_or("Orfana non indicizzata")?
                        .1
                        .push(counterpart);
                }
                let mut query=transaction.prepare(&format!("SELECT m.target,lp.id,lp.title,lp.outgoing,m.reference,bp.id,bp.title,bt.id,bt.title FROM {matches} m CROSS JOIN pages lp ON lp.language=m.language AND lp.id=m.source CROSS JOIN pages bp ON bp.language=m.reference AND bp.id=m.reference_source CROSS JOIN pages bt ON bt.language=m.reference AND bt.id=m.reference_target WHERE m.language=? AND m.target IN ({ids}) ORDER BY m.target,lp.outgoing!=0,lp.title,lp.id,m.reference"))?;
                let mut rows = query.query([&language])?;
                let read =
                    |row: &rusqlite::Row<'_>| -> rusqlite::Result<(i64, crate::CandidateEdge)> {
                        Ok((
                            row.get(0)?,
                            (
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                                row.get(6)?,
                                row.get(7)?,
                                row.get(8)?,
                            ),
                        ))
                    };
                let mut current = rows.next()?.map(read).transpose()?;
                let mut edge_count = 0;
                for id in block {
                    let (mut status, counterparts) =
                        prepared.remove(id).ok_or("Orfana non indicizzata")?;
                    let mut candidates = Vec::<MatchCandidate>::new();
                    while current.as_ref().is_some_and(|r| r.0 == *id) {
                        let (_, edge) = current.take().ok_or("Evidenza mancante")?;
                        let (
                            source,
                            title,
                            outgoing,
                            reference,
                            reference_source,
                            source_title,
                            reference_target,
                            target_title,
                        ) = edge;
                        if status != "compared"
                            || source <= 0
                            || title.is_empty()
                            || reference.is_empty()
                            || reference_source <= 0
                            || source_title.is_empty()
                            || reference_target <= 0
                            || target_title.is_empty()
                        {
                            return Err("Evidenza candidata non valida".into());
                        }
                        let evidence = MatchEvidence {
                            language: reference,
                            source_page_id: reference_source,
                            source_title,
                            target_page_id: reference_target,
                            target_title,
                        };
                        if let Some(candidate) =
                            candidates.last_mut().filter(|c| c.page_id == source)
                        {
                            candidate.evidence.push(evidence);
                        } else {
                            candidates.push(MatchCandidate {
                                dead_end: outgoing == 0,
                                evidence: vec![evidence],
                                out_degree: outgoing,
                                page_id: source,
                                title,
                            });
                        }
                        edge_count += 1;
                        current = rows.next()?.map(read).transpose()?;
                    }
                    if status == "compared"
                        && !counterparts
                            .iter()
                            .any(|c| c["status"] == "orphan" || c["status"] == "non_orphan")
                    {
                        status = "counterpart_unavailable";
                    }
                    let count = if status == "compared" {
                        Some(candidates.len())
                    } else {
                        None
                    };
                    let record = MatchRecord {
                        status,
                        candidate_count: count,
                        counterparts,
                        candidates,
                    };
                    transaction.execute(
                        "INSERT INTO candidates VALUES(?,?,?,?,?)",
                        params![language, id, status, count, serde_json::to_string(&record)?],
                    )?;
                }
                if current.is_some() {
                    return Err("Evidenza di target inatteso".into());
                }
                Ok(edge_count)
            })?;
            if range.0 != 0 {
                continue;
            }
            metadata["comparison"] = json!({"rule":COMPARISON_RULE,"status":"compared","reference_languages":wikis.iter().filter(|w|w.0!=language).map(|w|&w.0).collect::<Vec<_>>(),"collections":provenance,"matching_source":"local page_props.wikibase_item from SQL dumps","ambiguous_items_excluded":ambiguous,"mapped_articles":mapped,"temporal_consistency":"independent_source_specific_intervals","interpretation":"candidates for manual review, not validated recommendations"});
            transaction.execute(
                "INSERT INTO comparison_metadata VALUES(?,?)",
                params![language, serde_json::to_string(&metadata)?],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

/// Stream one completed comparison member from the normalized indices. The
/// cursor retains a single page or complete final target record at a time.
#[cfg(feature = "cli")]
pub fn export_comparison_member(
    connection: &rusqlite::Connection,
    language: &str,
    output: &std::path::Path,
) -> DumpResult<()> {
    crate::runtime::phase("comparison.member", || {
        crate::runtime::check_cancelled()?;
        use std::io::{BufWriter, Write};
        if let Some(database) = connection.path().filter(|p| !p.is_empty()) {
            if resolved_path(output)? == resolved_path(std::path::Path::new(database))? {
                return Err("Output sovrapposto alla cache".into());
            }
        }
        let (encoded,expected)=connection.query_row("SELECT m.metadata,w.page_count FROM wikis w JOIN comparison_metadata m ON m.language=w.language WHERE w.language=?",[language],|r|Ok((r.get::<_,String>(0)?,r.get::<_,usize>(1)?)))?;
        let metadata: serde_json::Value = serde_json::from_str(&encoded)?;
        if metadata["language"] != language
            || metadata["complete"] != true
            || metadata["comparison"]["status"] != "compared"
        {
            return Err("Confronto incompleto".into());
        }
        write_atomic(output, |file| {
            let mut writer = BufWriter::with_capacity(65536, file);
            writer.write_all(b"{\"metadata\":")?;
            serde_json::to_writer(&mut writer, &metadata)?;
            writer.write_all(b",\"pages\":[")?;
            let mut query =
                connection.prepare("SELECT data FROM pages WHERE language=? ORDER BY position")?;
            let mut rows = query.query([language])?;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                if count > 0 {
                    writer.write_all(b",")?;
                }
                writer.write_all(row.get::<_, String>(0)?.as_bytes())?;
                count += 1;
            }
            if count != expected {
                return Err("Censimento del confronto incompleto".into());
            }
            writer.write_all(b"],\"link_candidates\":{")?;
            let mut query = connection
                .prepare("SELECT id,data FROM candidates WHERE language=? ORDER BY id")?;
            let mut rows = query.query([language])?;
            let mut first = true;
            while let Some(row) = rows.next()? {
                if !first {
                    writer.write_all(b",")?;
                }
                first = false;
                serde_json::to_writer(&mut writer, &row.get::<_, i64>(0)?.to_string())?;
                writer.write_all(b":")?;
                writer.write_all(row.get::<_, String>(1)?.as_bytes())?;
            }
            writer.write_all(b"}}")?;
            writer.flush()?;
            Ok(())
        })
    })
}
#[cfg(feature = "cli")]
#[test]
fn parallel_matches_preserve_serial_results_and_discard_failed_workers() -> DumpResult<()> {
    use rusqlite::Connection;
    let (dir, _) = export_directory(&std::env::temp_dir())?;
    let mut db = Connection::open(dir.path.join("graph.sqlite"))?;
    comparison_schema(&db)?;
    db.execute_batch(
        "INSERT INTO wikis VALUES('ca','{}',2),('it','{}',2),('en','{}',2);
        INSERT INTO comparison_inputs SELECT language,language,language,'{}' FROM wikis;
        INSERT INTO pages SELECT language,1,1,'Q1','target',language!='ca',0,language='ca',1,1,'{}' FROM wikis;
        INSERT INTO pages SELECT language,2,2,'Q2','source',0,1,1,1,1,'{}' FROM wikis;
        INSERT INTO items SELECT language,item,id FROM pages;
        INSERT INTO edges VALUES('it',1,2),('en',1,2);
        UPDATE pages SET title='' WHERE language='it' AND id=2;",
    )?;
    assert!(match_staged(&mut db, 3, 24576).is_err());
    let tables = [
        "comparison_matches",
        "comparison_pairs",
        "comparison_metadata",
        "candidates",
    ];
    for table in tables {
        assert_eq!(
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    db.execute_batch("UPDATE pages SET title='source' WHERE language='it' AND id=2")?;
    match_staged(&mut db, 2, 24576)?;
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM comparison_pairs", [], |r| r
            .get::<_, i64>(0))?,
        6
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM comparison_matches", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    for table in tables {
        db.execute_batch(&format!(
            "CREATE TEMP TABLE saved_{table} AS SELECT * FROM {table}; DELETE FROM {table}"
        ))?;
    }
    match_comparison(&mut db)?;
    for table in tables {
        for (a, b) in [("", "saved_"), ("saved_", "")] {
            let sql =
                format!("SELECT EXISTS(SELECT * FROM {a}{table} EXCEPT SELECT * FROM {b}{table})");
            assert!(!db.query_row(&sql, [], |r| r.get::<_, bool>(0))?, "{table}");
        }
    }
    Ok(())
}

#[cfg(feature = "cli")]
#[test]
fn parallel_ranges_reuse_completed_targets_with_sparse_ids() -> DumpResult<()> {
    let (dir, _) = export_directory(&std::env::temp_dir())?;
    let mut db = rusqlite::Connection::open(dir.path.join("graph.sqlite"))?;
    comparison_schema(&db)?;
    db.execute_batch(
        "INSERT INTO wikis VALUES('ca','{}',2050),('it','{}',2050),('en','{}',2050);
         INSERT INTO comparison_inputs SELECT language,language,language,'{}' FROM wikis;
         WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<2050)
         INSERT INTO pages SELECT language,i*7,i,'Q'||i,'x',language!='ca' AND i>1,1,
             language='ca' OR i=1,1,1,'{}' FROM wikis CROSS JOIN seq;
         INSERT INTO items SELECT language,item,id FROM pages;
         INSERT INTO edges SELECT language,id,7 FROM pages WHERE incoming>0;",
    )?;
    match_comparison(&mut db)?;
    let tables = [
        "comparison_matches",
        "comparison_pairs",
        "comparison_metadata",
        "candidates",
    ];
    for table in tables {
        db.execute_batch(&format!(
            "CREATE TEMP TABLE saved_{table} AS SELECT * FROM {table}"
        ))?;
    }
    for saved in ["ca", "en"] {
        db.execute("DELETE FROM comparison_matches WHERE language!=?", [saved])?;
        db.execute("DELETE FROM comparison_pairs WHERE language!=?", [saved])?;
        match_staged(&mut db, 4, 65536)?;
        for table in tables {
            for (a, b) in [("", "saved_"), ("saved_", "")] {
                let sql = format!(
                    "SELECT EXISTS(SELECT * FROM {a}{table} EXCEPT SELECT * FROM {b}{table})"
                );
                assert!(!db.query_row(&sql, [], |r| r.get::<_, bool>(0))?, "{table}");
            }
        }
    }
    Ok(())
}
