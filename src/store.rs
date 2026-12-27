//! One immutable, relational publication for the complete selected census.
//! JSON is an HTTP encoding and a lossless encoding of scientific attributes,
//! not a second on-disk publication. Reviews live in their independent store.
mod catalog;
pub use catalog::{combine_censuses, publish_editorial_catalog};
mod publication;
mod query;
mod resources;
use crate::dumps::{self, DumpResult};
pub use publication::{publish, publish_editorial_copy, refresh_registration_cohorts};
pub use query::PageQuery;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs::File, io::BufReader, path::Path};

pub const RULE: &str = "relational_census_v1";
pub(crate) const EDITORIAL_RANKING: &str = "local_title_distinct_languages_v1";
const PAGE_SIZE: i64 = 25;

fn read(path: &Path) -> DumpResult<Value> {
    Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
}

fn filename(value: &Value) -> DumpResult<&str> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && *s != "."
                && *s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        .ok_or_else(|| "Nome della risorsa non valido".into())
}

fn encode(value: &Value) -> DumpResult<String> {
    Ok(serde_json::to_string(value)?)
}

fn intern(
    db: &Connection,
    cache: &mut std::collections::HashMap<String, i64>,
    value: &str,
) -> DumpResult<i64> {
    if let Some(id) = cache.get(value) {
        return Ok(*id);
    }
    db.prepare_cached("INSERT OR IGNORE INTO texts(value) VALUES(?)")?
        .execute([value])?;
    let id = db
        .prepare_cached("SELECT id FROM texts WHERE value=?")?
        .query_row([value], |r| r.get(0))?;
    if cache.len() == 4096 {
        cache.clear();
    }
    cache.insert(value.to_owned(), id);
    Ok(id)
}

fn decode_page(data: String, id: i64, title: String, orphan: bool) -> DumpResult<Value> {
    let mut page: Value = serde_json::from_str(&data)?;
    page["page_id"] = json!(id);
    page["title"] = json!(title);
    page["orphan"] = json!(orphan);
    Ok(page)
}

fn fingerprint(db: &Connection) -> DumpResult<String> {
    fingerprint_schema(db, "main")
}

fn fingerprint_schema(db: &Connection, schema: &str) -> DumpResult<String> {
    fingerprint_with_pages(db, schema, |_| Ok(()))
}

fn fingerprint_with_pages(
    db: &Connection,
    schema: &str,
    mut observe: impl FnMut(&rusqlite::Row<'_>) -> DumpResult<()>,
) -> DumpResult<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for (table, order) in [
        ("datasets", "language"),
        ("documents", "path"),
        ("texts", "id"),
        ("provenance", "language,kind"),
        ("pages", "language,id"),
        ("topics", "language,page_id,label"),
        ("targets", "language,id"),
        ("candidates", "language,target,source"),
        ("evidence", "language,target,source,position"),
        ("shortlists", "language,target,source"),
        ("creators", "dataset,key"),
        ("publication", "key"),
    ] {
        hash.update((table.len() as u64).to_le_bytes());
        hash.update(table.as_bytes());
        let exclude = if table == "publication" {
            " WHERE key!='integrity_sha256'"
        } else {
            ""
        };
        let mut query = db.prepare(&format!(
            "SELECT * FROM {schema}.{table}{exclude} ORDER BY {order}"
        ))?;
        let columns = query.column_count();
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            crate::runtime::check_cancelled()?;
            if table == "pages" {
                observe(row)?;
            }
            hash.update([255]);
            for column in 0..columns {
                use rusqlite::types::ValueRef;
                match row.get_ref(column)? {
                    ValueRef::Null => hash.update([0]),
                    ValueRef::Integer(n) => {
                        hash.update([1]);
                        hash.update(n.to_le_bytes());
                    }
                    ValueRef::Real(n) => {
                        hash.update([2]);
                        hash.update(n.to_le_bytes());
                    }
                    ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                        hash.update([3]);
                        hash.update((bytes.len() as u64).to_le_bytes());
                        hash.update(bytes);
                    }
                }
            }
        }
    }
    Ok(crate::dumps::hex_digest(hash.finalize()))
}

fn hidden_category(category: &str) -> DumpResult<(bool, bool)> {
    static MARKS: std::sync::OnceLock<Result<regex::Regex, regex::Error>> =
        std::sync::OnceLock::new();
    let marks = MARKS
        .get_or_init(|| regex::Regex::new(r"\p{M}"))
        .as_ref()
        .map_err(|error| error.to_string())?;
    let normalized = category
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            '_' => ' ',
            c => c,
        })
        .collect::<String>();
    let normalized = marks
        .replace_all(&normalized, "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let special = matches!(
        normalized.as_str(),
        "disambigua"
            | "disambigue"
            | "disambiguazione"
            | "disambiguazioni"
            | "disanbigua"
            | "disanbigue"
            | "registar da pagin da desambiguazziun"
            | "pagine di disambiguazione"
            | "disambiguation"
            | "disambiguation pages"
            | "pagines de desambiguacio"
            | "paginas de desambiguacao"
            | "homonymie"
            | "homonymies"
            | "insiemi di caratteri"
            | "set di caratteri"
            | "character sets"
            | "jeux de caracteres"
            | "conjunts de caracters"
            | "conjuntos de caracteres"
    );
    let redirect = matches!(
        normalized.as_str(),
        "redirect"
            | "redirects"
            | "pagine di redirect"
            | "redirezioni"
            | "redireccions"
            | "redirecionamentos"
            | "redirections"
    );
    Ok((special, redirect))
}

pub struct Census {
    db: Connection,
    catalog: Vec<catalog::Member>,
}

impl Census {
    /// Bounded publication-receipt checks, without scanning scientific rows.
    /// This does not replace full content verification during publication/reuse.
    pub(crate) fn publication_hash(&self) -> DumpResult<String> {
        let checksum: String = self.db.query_row(
            "SELECT data FROM publication WHERE key='integrity_sha256'",
            [],
            |r| r.get(0),
        )?;
        if checksum.len() != 64
            || !checksum
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("Impronta della raccolta pubblicata non valida".into());
        }
        Ok(checksum)
    }

    pub fn verify_metadata(&self) -> DumpResult<()> {
        self.publication_hash()?;
        if !self.identity()?.is_object() {
            return Err("Identità della raccolta pubblicata non valida".into());
        }
        let manifest = self.manifest()?;
        let entries = manifest
            .as_array()
            .filter(|entries| !entries.is_empty())
            .ok_or("Manifest della raccolta pubblicata mancante")?;
        if entries.iter().any(|entry| {
            entry["storage"] != RULE
                || filename(&entry["file"]).is_err()
                || entry
                    .get("explorers")
                    .is_some_and(|value| !value.is_boolean())
        }) {
            return Err("Manifest della raccolta pubblicata non valido".into());
        }
        Ok(())
    }

    /// Full bounded verification is for publication/reuse, never each HTTP query.
    pub fn verify(&self) -> DumpResult<()> {
        let expected: String = self.db.query_row(
            "SELECT data FROM publication WHERE key='integrity_sha256'",
            [],
            |r| r.get(0),
        )?;
        for (i, member) in self.catalog.iter().enumerate() {
            if fingerprint_schema(&self.db, &format!("part{i}"))? != member.hash {
                return Err("Checksum della raccolta editoriale non corrispondente".into());
            }
        }
        if fingerprint(&self.db)? != expected {
            return Err("Checksum della raccolta non corrispondente".into());
        }
        Ok(())
    }
    pub fn open(path: &Path) -> DumpResult<Self> {
        Self::from_connection(Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?)
    }

    // Only the HTTP service reads immutable, atomically replaced publications.
    // Avoid SQLite locking and journal probes on Toolforge's network filesystem.
    // Reopen for each request so the next one sees any newly published inode.
    pub(crate) fn open_published(path: &Path) -> DumpResult<Self> {
        Self::from_connection(Connection::open_with_flags(
            immutable_uri(path)?.as_str(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?)
    }

    fn from_connection(db: Connection) -> DumpResult<Self> {
        db.execute_batch("PRAGMA cache_size=-8192; PRAGMA temp_store=FILE")?;
        let rule: String =
            db.query_row("SELECT data FROM publication WHERE key='rule'", [], |r| {
                r.get(0)
            })?;
        if rule != RULE {
            return Err("Versione del database non supportata".into());
        }
        let catalog = catalog::attach(&db)?;
        Ok(Self { db, catalog })
    }
    pub fn identity(&self) -> DumpResult<Value> {
        self.json("SELECT data FROM publication WHERE key='identity'", [])
    }
    fn json<P: rusqlite::Params>(&self, sql: &str, params: P) -> DumpResult<Value> {
        Ok(serde_json::from_str(&self.db.query_row(
            sql,
            params,
            |r| r.get::<_, String>(0),
        )?)?)
    }
    pub fn manifest(&self) -> DumpResult<Value> {
        self.json("SELECT data FROM documents WHERE path='manifest.json'", [])
    }
    fn entry(&self, dataset: &str) -> DumpResult<Value> {
        self.manifest()?
            .as_array()
            .and_then(|a| a.iter().find(|e| e["file"] == dataset))
            .cloned()
            .ok_or_else(|| "Raccolta non approvata".into())
    }
    fn meta(&self, language: &str) -> DumpResult<(Value, u64)> {
        let (meta, count): (String, u64) = self.db.query_row(
            "SELECT metadata,page_count FROM datasets WHERE language=?",
            [language],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((serde_json::from_str(&meta)?, count))
    }
    fn page(&self, language: &str, id: i64) -> DumpResult<Value> {
        let (data, title, orphan) = self.db.query_row(
            "SELECT data,title,orphan FROM pages WHERE language=? AND id=?",
            params![language, id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )?;
        decode_page(data, id, title, orphan)
    }
}

fn immutable_uri(path: &Path) -> DumpResult<reqwest::Url> {
    let mut uri = reqwest::Url::from_file_path(std::path::absolute(path)?)
        .map_err(|_| "Percorso della raccolta non valido")?;
    uri.set_query(Some("mode=ro&immutable=1"));
    Ok(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_cache_eviction_keeps_exact_sql_identities_and_a_bounded_number_of_keys() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE texts(id INTEGER PRIMARY KEY,value TEXT NOT NULL UNIQUE)")
            .unwrap();
        let mut cache = std::collections::HashMap::new();
        let mut expected = Vec::new();
        for value in ["", "è", "e\u{0300}", "雪", "L'àncora", "Same title"] {
            let id = intern(&db, &mut cache, value).unwrap();
            assert_eq!(intern(&db, &mut cache, value).unwrap(), id);
            expected.push((value, id));
        }
        assert_ne!(expected[1].1, expected[2].1);
        for id in 0..9000 {
            intern(&db, &mut cache, &format!("Other title {id}")).unwrap();
            assert!(cache.len() <= 4096);
        }
        for (value, id) in expected {
            assert_eq!(intern(&db, &mut cache, value).unwrap(), id);
        }
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM texts", [], |row| row.get::<_, u64>(0))
                .unwrap(),
            9006
        );
    }
}
