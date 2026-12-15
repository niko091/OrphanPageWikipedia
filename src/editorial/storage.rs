use super::{votes::VoteContext, *};

const VOTE_SCHEMA: &str = "(
    user_id BIGINT NOT NULL, language VARCHAR(20) NOT NULL, target_id BIGINT NOT NULL,
    positive BOOLEAN NOT NULL CHECK (positive IN (0, 1)), voted_at VARCHAR(32) NOT NULL,
    dataset VARCHAR(255) NOT NULL, sort_order VARCHAR(32) NOT NULL,
    list_page BIGINT NOT NULL, page_position BIGINT NOT NULL,
    PRIMARY KEY (user_id, language, sort_order, target_id))";
const VOTE_COLUMNS: &str = "user_id, language, target_id, positive, voted_at, dataset, sort_order, list_page, page_position";

#[derive(Clone)]
pub enum ReviewDatabase {
    Sqlite(PathBuf),
    Mysql(mysql::Opts),
    Unconfigured,
}

impl ReviewDatabase {
    pub fn from_environment(root: &Path, sqlite: Option<PathBuf>) -> Result<Self, String> {
        let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
        if let Some(database) = env("ORPHANWIKI_REVIEW_MYSQL_DATABASE") {
            let mut defaults = BTreeMap::new();
            if let Some(path) = env("ORPHANWIKI_REVIEW_MYSQL_DEFAULTS_FILE") {
                let text = std::fs::read_to_string(path)
                    .map_err(|_| "File di configurazione ToolsDB non leggibile")?;
                defaults = client_defaults(&text)?;
            }
            let user = env("TOOL_TOOLSDB_USER").or_else(|| defaults.remove("user"));
            let password = env("TOOL_TOOLSDB_PASSWORD").or_else(|| defaults.remove("password"));
            if user.is_none() || password.is_none() {
                return Err("Configurazione ToolsDB incompleta".into());
            }
            let host = env("ORPHANWIKI_REVIEW_MYSQL_HOST")
                .or_else(|| defaults.remove("host"))
                .unwrap_or_else(|| "tools.db.svc.wikimedia.cloud".into());
            let mut options = mysql::OptsBuilder::new()
                .db_name(Some(database))
                .ip_or_hostname(Some(host))
                .user(user)
                .pass(password)
                .tcp_connect_timeout(Some(Duration::from_secs(5)))
                .read_timeout(Some(Duration::from_secs(10)))
                .write_timeout(Some(Duration::from_secs(10)))
                .init(vec!["SET NAMES utf8mb4"]);
            if let Some(port) = defaults.remove("port") {
                options = options.tcp_port(port.parse().map_err(|_| "Porta ToolsDB non valida")?);
            }
            if let Some(socket) = defaults.remove("socket") {
                options = options.socket(Some(socket));
            }
            return Ok(Self::Mysql(options.into()));
        }
        if env("TOOL_DATA_DIR").is_some() || env("TOOL_TOOLSDB_USER").is_some() {
            return Ok(Self::Unconfigured);
        }
        Ok(Self::Sqlite(
            sqlite
                .or_else(|| env("ORPHANWIKI_REVIEW_SQLITE").map(PathBuf::from))
                .map(|p| root.join(p))
                .unwrap_or_else(|| root.join("data/editorial.sqlite")),
        ))
    }

    fn open(&self) -> ReviewResult<Storage> {
        Ok(match self {
            Self::Sqlite(path) => {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent).map_err(|_| ReviewError::unavailable())?;
                }
                let connection =
                    rusqlite::Connection::open(path).map_err(|_| ReviewError::unavailable())?;
                connection
                    .busy_timeout(Duration::from_secs(10))
                    .map_err(|_| ReviewError::unavailable())?;
                Storage::Sqlite(connection)
            }
            Self::Mysql(options) => Storage::Mysql(
                mysql::Conn::new(options.clone()).map_err(|_| ReviewError::unavailable())?,
            ),
            Self::Unconfigured => {
                return Err(ReviewError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Configurare ToolsDB per le valutazioni su Toolforge",
                ))
            }
        })
    }

    pub(super) fn connect_votes(&self) -> ReviewResult<VoteStorage> {
        let mut storage = self.open()?;
        const CURRENT: &str = "orphan_votes";
        storage.execute(
            &format!("CREATE TABLE IF NOT EXISTS {CURRENT} {VOTE_SCHEMA}"),
            &[],
        )?;
        let legacy = match &mut storage {
            Storage::Sqlite(db) => db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('orphan_votes') WHERE name='stars')",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|_| ReviewError::unavailable())?,
            Storage::Mysql(db) => db
                .query_first::<mysql::Row, _>("SHOW COLUMNS FROM orphan_votes LIKE 'stars'")
                .map_err(|_| ReviewError::unavailable())?
                .is_some(),
        };
        // Keep historical 1–5 ratings intact. Binary votes have no equivalent
        // for every historical rating and use their own table on legacy installs.
        let table = if legacy {
            let table = "orphan_binary_votes";
            storage.execute(
                &format!("CREATE TABLE IF NOT EXISTS {table} {VOTE_SCHEMA}"),
                &[],
            )?;
            table
        } else {
            CURRENT
        };
        storage.scope_votes_by_sort(table)?;
        Ok(VoteStorage { storage, table })
    }

    pub(super) fn connect(&self) -> ReviewResult<Storage> {
        let mut storage = self.open()?;
        let schema = if matches!(storage, Storage::Mysql(_)) {
            SCHEMA.replace(
                "reviewer VARCHAR(255)",
                "reviewer VARCHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
            )
        } else {
            SCHEMA.to_owned()
        };
        storage.execute(&schema, &[])?;
        Ok(storage)
    }
}

pub(super) fn client_defaults(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut client = false;
    let mut result = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with(['#', ';']))
    {
        if line.starts_with('[') && line.ends_with(']') {
            client = line == "[client]";
        } else if client {
            let (key, value) = line
                .split_once('=')
                .ok_or("Configurazione ToolsDB non valida")?;
            let value = value.trim();
            let value = if value.starts_with(['\'', '"']) {
                if value.len() < 2 || value.as_bytes().first() != value.as_bytes().last() {
                    return Err("Configurazione ToolsDB non valida".into());
                }
                &value[1..value.len() - 1]
            } else {
                value
            };
            result.insert(key.trim().into(), value.into());
        }
    }
    Ok(result)
}

pub(super) enum SqlValue {
    Text(String),
    Number(u64),
}
impl From<&str> for SqlValue {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}
impl From<u64> for SqlValue {
    fn from(value: u64) -> Self {
        Self::Number(value)
    }
}

pub(super) enum Storage {
    Sqlite(rusqlite::Connection),
    Mysql(mysql::Conn),
}

pub(super) struct VoteStorage {
    storage: Storage,
    table: &'static str,
}

impl VoteStorage {
    pub(super) fn votes(
        &mut self,
        user_id: u64,
        language: &str,
        sort_order: &str,
        ids: &[u64],
    ) -> ReviewResult<BTreeMap<u64, bool>> {
        let markers = vec!["?"; ids.len()].join(",");
        let table = self.table;
        let sql = format!("SELECT target_id, positive FROM {table} WHERE user_id=? AND language=? AND sort_order=? AND target_id IN ({markers})");
        let mut values = vec![user_id.into(), language.into(), sort_order.into()];
        values.extend(ids.iter().copied().map(SqlValue::from));
        match &mut self.storage {
            Storage::Sqlite(db) => {
                let mut statement = db.prepare(&sql).map_err(|_| ReviewError::unavailable())?;
                let rows = statement
                    .query_map(
                        rusqlite::params_from_iter(Storage::sqlite_parameters(&values)),
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(|_| ReviewError::unavailable())?;
                rows.collect::<Result<_, _>>()
                    .map_err(|_| ReviewError::unavailable())
            }
            Storage::Mysql(db) => {
                let rows: Vec<(u64, bool)> = db
                    .exec(&sql, Storage::mysql_parameters(&values))
                    .map_err(|_| ReviewError::unavailable())?;
                Ok(rows.into_iter().collect())
            }
        }
    }

    pub(super) fn save_vote(
        &mut self,
        user_id: u64,
        context: &VoteContext,
        positive: bool,
    ) -> ReviewResult<()> {
        let now: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
        let voted_at = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let values = [
            user_id.into(),
            context.language.as_str().into(),
            context.target_id.into(),
            u64::from(positive).into(),
            voted_at.as_str().into(),
            context.dataset.as_str().into(),
            context.sort_order.as_str().into(),
            context.list_page.into(),
            context.page_position.into(),
        ];
        let table = self.table;
        let insert = format!("INSERT INTO {table} ({VOTE_COLUMNS}) VALUES (?,?,?,?,?,?,?,?,?)");
        let update = match &self.storage {
            Storage::Sqlite(_) => "ON CONFLICT (user_id, language, sort_order, target_id) DO UPDATE SET positive=excluded.positive, voted_at=excluded.voted_at,
                dataset=excluded.dataset, list_page=excluded.list_page, page_position=excluded.page_position",
            Storage::Mysql(_) => "ON DUPLICATE KEY UPDATE positive=VALUES(positive), voted_at=VALUES(voted_at),
                dataset=VALUES(dataset), list_page=VALUES(list_page), page_position=VALUES(page_position)",
        };
        self.storage
            .execute(&format!("{insert} {update}"), &values)?;
        Ok(())
    }

    pub(super) fn delete_vote(&mut self, user_id: u64, context: &VoteContext) -> ReviewResult<()> {
        let table = self.table;
        self.storage.execute(
            &format!("DELETE FROM {table} WHERE user_id=? AND language=? AND sort_order=? AND target_id=?"),
            &[
                user_id.into(),
                context.language.as_str().into(),
                context.sort_order.as_str().into(),
                context.target_id.into(),
            ],
        )?;
        Ok(())
    }
}

impl Storage {
    fn scope_votes_by_sort(&mut self, table: &str) -> ReviewResult<()> {
        match self {
            Self::Sqlite(db) => {
                let scoped = |db: &rusqlite::Connection| {
                    db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name='sort_order' AND pk>0)",
                        [table],
                        |row| row.get::<_, bool>(0),
                    )
                };
                (|| -> rusqlite::Result<()> {
                    if scoped(db)? {
                        return Ok(());
                    }
                    let transaction =
                        db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    if !scoped(&transaction)? {
                        // The stored sort order identifies the sole selection for each old vote.
                        let incoming = format!("{table}_by_sort");
                        transaction.execute_batch(&format!(
                            "CREATE TABLE {incoming} {VOTE_SCHEMA};
                             INSERT INTO {incoming} ({VOTE_COLUMNS}) SELECT {VOTE_COLUMNS} FROM {table};
                             DROP TABLE {table};
                             ALTER TABLE {incoming} RENAME TO {table};"
                        ))?;
                    }
                    transaction.commit()
                })()
                .map_err(|_| ReviewError::unavailable())
            }
            Self::Mysql(db) => {
                let scoped: Option<u8> = db
                    .exec_first(
                        "SELECT 1 FROM information_schema.STATISTICS
                         WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME=?
                           AND INDEX_NAME='PRIMARY' AND COLUMN_NAME='sort_order'",
                        (table,),
                    )
                    .map_err(|_| ReviewError::unavailable())?;
                if scoped.is_none() {
                    // Replacing the key in one statement preserves all vote rows.
                    db.query_drop(format!(
                        "ALTER TABLE {table} DROP PRIMARY KEY,
                         ADD PRIMARY KEY (user_id, language, sort_order, target_id)"
                    ))
                    .map_err(|_| ReviewError::unavailable())?;
                }
                Ok(())
            }
        }
    }

    fn sqlite_parameters(values: &[SqlValue]) -> Vec<rusqlite::types::Value> {
        values
            .iter()
            .map(|v| match v {
                SqlValue::Text(v) => rusqlite::types::Value::Text(v.clone()),
                SqlValue::Number(v) => rusqlite::types::Value::Integer(*v as i64),
            })
            .collect()
    }

    fn mysql_parameters(values: &[SqlValue]) -> mysql::Params {
        mysql::Params::Positional(
            values
                .iter()
                .map(|v| match v {
                    SqlValue::Text(v) => mysql::Value::from(v.as_str()),
                    SqlValue::Number(v) => mysql::Value::from(*v),
                })
                .collect(),
        )
    }

    fn execute(&mut self, sql: &str, values: &[SqlValue]) -> ReviewResult<u64> {
        match self {
            Self::Sqlite(db) => db
                .execute(
                    sql,
                    rusqlite::params_from_iter(Self::sqlite_parameters(values)),
                )
                .map(|n| n as u64)
                .map_err(|_| ReviewError::unavailable()),
            Self::Mysql(db) => {
                db.exec_drop(sql, Self::mysql_parameters(values))
                    .map_err(|_| ReviewError::unavailable())?;
                Ok(db.affected_rows())
            }
        }
    }

    pub(super) fn read(&mut self, sql: &str, values: &[SqlValue]) -> ReviewResult<Vec<Review>> {
        match self {
            Self::Sqlite(db) => {
                let mut statement = db.prepare(sql).map_err(|_| ReviewError::unavailable())?;
                let rows = statement
                    .query_map(
                        rusqlite::params_from_iter(Self::sqlite_parameters(values)),
                        |row| {
                            Ok(Review {
                                language: row.get(0)?,
                                source_id: row.get(1)?,
                                target_id: row.get(2)?,
                                status: row.get(3)?,
                                version: row.get(4)?,
                                updated_at: row.get(5)?,
                                reviewer: row.get(6)?,
                            })
                        },
                    )
                    .map_err(|_| ReviewError::unavailable())?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|_| ReviewError::unavailable())
            }
            Self::Mysql(db) => {
                let rows: Vec<mysql::Row> = db
                    .exec(sql, Self::mysql_parameters(values))
                    .map_err(|_| ReviewError::unavailable())?;
                rows.into_iter()
                    .map(|row| {
                        let (language, source_id, target_id, status, version, updated_at, reviewer) =
                            mysql::from_row_opt(row).map_err(|_| ReviewError::unavailable())?;
                        Ok(Review {
                            language,
                            source_id,
                            target_id,
                            status,
                            version,
                            updated_at,
                            reviewer,
                        })
                    })
                    .collect()
            }
        }
    }

    pub(super) fn save(&mut self, body: &Submission, reviewer: &str) -> ReviewResult<Review> {
        let begin = if matches!(self, Self::Sqlite(_)) {
            "BEGIN IMMEDIATE"
        } else {
            "START TRANSACTION"
        };
        self.execute(begin, &[])?;
        let result = self.update(body, reviewer);
        match result {
            Ok(review) => {
                if let Err(error) = self.execute("COMMIT", &[]) {
                    let _ = self.execute("ROLLBACK", &[]);
                    return Err(error);
                }
                Ok(review)
            }
            Err(error) => {
                let _ = self.execute("ROLLBACK", &[]);
                Err(error)
            }
        }
    }

    fn update(&mut self, body: &Submission, reviewer: &str) -> ReviewResult<Review> {
        let now: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
        let now = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        let identity = || {
            vec![
                body.language.as_str().into(),
                body.source_id.into(),
                body.target_id.into(),
            ]
        };
        let mut values = identity();
        values.extend(["not_fixed".into(), 0.into(), now.as_str().into(), "".into()]);
        let insert = if matches!(self, Self::Sqlite(_)) {
            "INSERT OR IGNORE"
        } else {
            "INSERT IGNORE"
        };
        self.execute(
            &format!("{insert} INTO editorial_reviews ({COLUMNS}) VALUES (?,?,?,?,?,?,?)"),
            &values,
        )?;
        let mut values = vec![
            body.status.as_str().into(),
            now.as_str().into(),
            reviewer.into(),
        ];
        values.extend(identity());
        values.push(body.version.into());
        let changed = self.execute("UPDATE editorial_reviews SET status=?, version=version+1, updated_at=?, reviewer=? WHERE language=? AND source_id=? AND target_id=? AND version=?", &values)?;
        let current = self.read(&format!("SELECT {COLUMNS} FROM editorial_reviews WHERE language=? AND source_id=? AND target_id=?"), &identity())?
            .pop().ok_or_else(ReviewError::unavailable)?;
        if changed == 0 {
            return Err(ReviewError { status: StatusCode::CONFLICT,
                message: "La coppia è stata valutata da un altro utente. Controlla lo stato aggiornato e riprova.", current: Some(Box::new(current)) });
        }
        Ok(current)
    }
}

// OAuth tokens are exchanged only on the server and discarded after identification.
