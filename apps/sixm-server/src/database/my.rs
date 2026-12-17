//! An owner's MySQL or MariaDB server instead of SQLite files
//! (`[database] url = "mysql://..."`).
//!
//! Each resource or group has a database and a user of its own, which may
//! reach that database and nothing else: the server itself keeps one resource
//! out of another's tables. The user's password is new each time a connection
//! is opened, and is never written down. `my_sql` keeps a script to the kinds
//! of statement it has with SQLite. The driver is synchronous, as the workers
//! are; a watch thread ends a query that runs past its time.
use super::*;
use mysql::{
    Column, Conn, Opts, OptsBuilder, Params, Row, SslOpts, Value,
    consts::{ColumnFlags, ColumnType},
    prelude::Queryable,
};
use std::sync::Mutex;

/// How long a connection may take.
const CONNECT: Duration = Duration::from_secs(5);
/// How long a commit may take before nobody knows how it ended.
const COMMIT: Duration = Duration::from_secs(10);
/// How long to ask MySQL to end a query.
const CANCEL: Duration = Duration::from_secs(1);
/// After a failed connection, requests are refused for this long at once: a
/// server that is down must not hold up everyone waiting on the worker.
const PAUSE: Duration = Duration::from_secs(3);
/// MySQL takes no longer name for a database.
const NAME_MOST: usize = 64;
/// The connections a user may have: one, the one that ends a query past its
/// time, and those of a server that is stopping.
const USER_MOST: usize = 4;
/// All a resource's user may do, and only in its own database.
const RIGHTS: [&str; 9] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "ALTER",
    "INDEX",
    "REFERENCES",
];
const LOST: &str = "database connection lost";
const FORM: &str = "(mysql://user:password@host/sixm)";

/// Whether `url` is for MySQL or MariaDB rather than PostgreSQL.
pub(super) fn takes(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    url.starts_with("mysql://") || url.starts_with("mariadb://")
}

/// The file name of the resources in `mysql_resources`, in place of their
/// SQLite files: no SQLite file can have it, those end in `.db`.
pub(super) const SHARED: &str = "shared.mysql";

pub(super) struct Mysql(Arc<Server>);
struct Server {
    owner: Opts,
    /// With `url`, the name there: the start of each resource's database.
    /// With `mysql`, the one database the resources share.
    prefix: String,
    /// `[database] mysql`: the database exists, and is used with the
    /// address's own user, as written. Nothing is made, nothing checked.
    shared: bool,
    failed: Mutex<Option<Instant>>,
}

/// `[database] mysql`: the resources in `mysql_resources` on one database of
/// the owner's, all the others in SQLite files as before.
pub(super) struct Split {
    pub(super) shared: DatabaseResult<Mysql>,
    pub(super) files: store::Sqlite,
}
impl store::Backend for Split {
    fn open(&self, settings: &Settings, ticket: &Ticket) -> DatabaseResult<Box<dyn store::Store>> {
        if ticket.file != SHARED {
            return self.files.open(settings, ticket);
        }
        // Never SQLite instead: the data would seem gone.
        self.shared
            .as_ref()
            .map_err(Clone::clone)?
            .open(settings, ticket)
    }
}

/// The address without one `key=value` of its query, and whether it was there.
fn without(url: &str, pair: &str) -> (String, bool) {
    let Some((base, query)) = url.split_once('?') else {
        return (url.to_owned(), false);
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|p| !p.eq_ignore_ascii_case(pair))
        .collect();
    let found = kept.len() != query.split('&').count();
    (
        if kept.is_empty() {
            base.to_owned()
        } else {
            format!("{base}?{}", kept.join("&"))
        },
        found,
    )
}

impl Mysql {
    /// `[database] url`: a database and a user for each resource.
    pub(super) fn new(url: &pg::Url, ca: Option<&Path>) -> DatabaseResult<Self> {
        Self::make(url, ca, false)
    }
    /// `[database] mysql`: one database that exists, shared as it is.
    pub(super) fn shared(url: &pg::Url, ca: Option<&Path>) -> DatabaseResult<Self> {
        Self::make(url, ca, true)
    }
    fn make(url: &pg::Url, ca: Option<&Path>, shared: bool) -> DatabaseResult<Self> {
        let key = if shared { "mysql" } else { "url" };
        let text = url.0.trim();
        let rest = ["mysql://", "mariadb://"]
            .iter()
            .find_map(|scheme| {
                text.get(..scheme.len())
                    .filter(|s| s.eq_ignore_ascii_case(scheme))
                    .map(|_| &text[scheme.len()..])
            })
            .ok_or(format!("{key} is not a MySQL address {FORM}"))?;
        let text = format!("mysql://{rest}");
        // As with PostgreSQL; the driver doesn't know it.
        let (text, plain) = without(&text, "sslmode=disable");
        // The parser's own message can quote a part of the address.
        let parsed =
            Opts::from_url(&text).map_err(|_| format!("{key} is not a MySQL address {FORM}"))?;
        let prefix = parsed
            .get_db_name()
            .ok_or(format!("{key} names no database {FORM}"))?
            .to_owned();
        if parsed.get_user().is_none_or(str::is_empty) {
            return Err(format!("{key} needs a user and a host {FORM}"));
        }
        if !shared
            && (prefix.is_empty()
                || prefix.len() > 32
                || !prefix
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        {
            return Err("the database in url starts each resource's database name: use up to 32 letters, digits and _".into());
        }
        let local = parsed.addr_is_loopback();
        let mut owner = OptsBuilder::from_opts(parsed)
            .db_name(None::<String>)
            .tcp_connect_timeout(Some(CONNECT))
            .read_timeout(Some(CONNECT * 2))
            .write_timeout(Some(CONNECT * 2));
        // The same address every time: not a local socket the server names.
        if !text.contains("prefer_socket=") {
            owner = owner.prefer_socket(false);
        }
        if !plain && (!local || ca.is_some()) {
            // The driver asks rustls for the process's choice; this server's is ring.
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            let mut tls = SslOpts::default();
            if let Some(path) = ca {
                use rustls::pki_types::{CertificateDer, pem::PemObject};
                let mut added = 0;
                for cert in
                    CertificateDer::pem_file_iter(path).map_err(|_| "cannot read the ca file")?
                {
                    cert.map_err(|_| "the ca file is not PEM")?;
                    added += 1;
                }
                if added == 0 {
                    return Err("the ca file holds no certificate".into());
                }
                tls = tls.with_root_cert_path(Some(path.to_path_buf()));
            }
            owner = owner.ssl_opts(tls);
        }
        Ok(Self(Arc::new(Server {
            owner: owner.into(),
            prefix,
            shared,
            failed: Mutex::new(None),
        })))
    }
}

/// The database of a resource's or group's file name, and its user. Users
/// are shared by every database of a MySQL server, so the name is made from
/// the database's; MySQL takes 32 characters for it.
fn names(file: &str, prefix: &str) -> DatabaseResult<(String, String)> {
    let name = file.strip_suffix(".db").ok_or("database name")?;
    let schema = match name.strip_prefix("group.") {
        Some(group) => format!("group_{group}"),
        None => format!("res_{name}"),
    };
    let database = format!("{prefix}_{schema}");
    if database.len() > NAME_MOST {
        return Err(format!(
            "{database} is too long: MySQL takes {NAME_MOST} characters for the database's and the resource's name"
        ));
    }
    let user = format!(
        "sixm_{}",
        &larp_net::update::sha256_hex(database.as_bytes())[..24]
    );
    Ok((database, user))
}

fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// In `GRANT ... ON`, `_` and `%` match any character; here they are themselves.
fn exactly(database: &str) -> String {
    quote(
        &database
            .replace('\\', "\\\\")
            .replace('_', "\\_")
            .replace('%', "\\%"),
    )
}

/// Whether `SHOW GRANTS` says the user may do only what a resource may: use
/// its own database. No role, no other database, nothing to pass on.
fn rights_ok(lines: &[String], database: &str) -> bool {
    let mut own = false;
    for line in lines {
        let Some((rights, rest)) = line
            .strip_prefix("GRANT ")
            .and_then(|l| l.split_once(" ON "))
        else {
            return false;
        };
        let Some((object, _)) = rest.split_once(" TO ") else {
            return false;
        };
        if line.contains("GRANT OPTION") {
            return false;
        }
        match object.replace(['`', '\\'], "") {
            all if all == "*.*" && rights == "USAGE" => {}
            one if one == format!("{database}.*")
                && rights.split(", ").all(|r| RIGHTS.contains(&r)) =>
            {
                own = true
            }
            _ => return false,
        }
    }
    own
}

/// The session every request starts from: UTF-8 with 4 bytes, UTC, and the
/// server's own SQL mode without what would change how `my_sql` reads text.
fn session(mode: &str) -> String {
    let parts: Vec<&str> = mode.split(',').filter(|m| !m.is_empty()).collect();
    let kept: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|m| !matches!(*m, "ANSI" | "ANSI_QUOTES" | "NO_BACKSLASH_ESCAPES"))
        .collect();
    let mut sql = "SET NAMES utf8mb4, time_zone = '+00:00'".to_owned();
    if kept.len() != parts.len()
        && kept
            .iter()
            .all(|m| m.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
    {
        sql.push_str(&format!(", sql_mode = '{}'", kept.join(",")));
    }
    sql
}

impl Server {
    /// As the owner: the database and the user, made when they are new, and
    /// a password for this one connection. Then as that user.
    fn enter(&self, settings: &Settings, file: &str) -> DatabaseResult<(Conn, Opts)> {
        let time = Duration::from_millis(settings.run_ms) + COMMIT;
        if self.shared {
            let opts = OptsBuilder::from_opts(self.owner.clone())
                .db_name(Some(self.prefix.clone()))
                .init(vec![session("")])
                .read_timeout(Some(time))
                .write_timeout(Some(time));
            let mut conn = Conn::new(opts.clone()).map_err(err)?;
            let mode: Option<String> = conn.query_first("SELECT @@GLOBAL.sql_mode").map_err(err)?;
            let init = session(&mode.unwrap_or_default());
            conn.query_drop(&init).map_err(err)?;
            return Ok((conn, opts.init(vec![init]).into()));
        }
        let (database, user) = names(file, &self.prefix)?;
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|_| "no random numbers")?;
        let secret: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let mut owner = Conn::new(self.owner.clone()).map_err(err)?;
        let who = format!("'{user}'@'%'");
        for sql in [
            format!(
                "CREATE DATABASE IF NOT EXISTS {} CHARACTER SET utf8mb4",
                quote(&database)
            ),
            format!("CREATE USER IF NOT EXISTS {who} IDENTIFIED BY '{secret}'"),
            format!(
                "ALTER USER {who} IDENTIFIED BY '{secret}' WITH MAX_USER_CONNECTIONS {USER_MOST}"
            ),
            format!(
                "GRANT {} ON {}.* TO {who}",
                RIGHTS.join(", "),
                exactly(&database)
            ),
        ] {
            owner.query_drop(sql).map_err(err)?;
        }
        let mode: Option<String> = owner.query_first("SELECT @@GLOBAL.sql_mode").map_err(err)?;
        drop(owner);
        let opts: Opts = OptsBuilder::from_opts(self.owner.clone())
            .user(Some(user))
            .pass(Some(secret))
            .db_name(Some(database.clone()))
            .init(vec![session(&mode.unwrap_or_default())])
            .read_timeout(Some(time))
            .write_timeout(Some(time))
            .into();
        let mut conn = Conn::new(opts.clone()).map_err(err)?;
        let rights: Vec<String> = conn.query("SHOW GRANTS").map_err(err)?;
        if !rights_ok(&rights, &database) {
            return Err(format!(
                "the user of {database} has rights a resource must not have"
            ));
        }
        Ok((conn, opts))
    }

    fn reach(&self, settings: &Settings, file: &str) -> DatabaseResult<(Conn, Opts)> {
        let failed = || self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if failed().is_some_and(|at| at.elapsed() < PAUSE) {
            return Err(format!("{LOST}: MySQL could not be reached a moment ago"));
        }
        let reached = self.enter(settings, file);
        *failed() = reached
            .as_ref()
            .is_err_and(|e| e.starts_with(LOST))
            .then(Instant::now);
        reached
    }
}

impl store::Backend for Mysql {
    fn open(&self, settings: &Settings, ticket: &Ticket) -> DatabaseResult<Box<dyn store::Store>> {
        let (conn, opts) = self.0.reach(settings, &ticket.file)?;
        Ok(Box::new(Link {
            server: self.0.clone(),
            conn,
            opts,
            open: false,
        }))
    }
}

/// Whether the connection itself failed, rather than a statement.
fn lost(e: &mysql::Error) -> bool {
    matches!(
        e,
        mysql::Error::IoError(_)
            | mysql::Error::CodecError(_)
            | mysql::Error::DriverError(_)
            | mysql::Error::TlsError(_)
    )
}

fn err(e: mysql::Error) -> String {
    let mysql::Error::MySqlError(db) = &e else {
        return if lost(&e) {
            format!("{LOST}: {e}")
        } else {
            e.to_string()
                .chars()
                .filter(|c| !c.is_control())
                .take(240)
                .collect()
        };
    };
    match db.code {
        // Ended by us, by MySQL's max_execution_time or MariaDB's max_statement_time.
        1317 | 3024 | 1969 => "database query timeout".into(),
        1044 | 1045 | 1142 | 1143 | 1227 | 1370 | 1095 => "database action not permitted".into(),
        1792 => "use db.run for writes".into(),
        1021 | 1114 => "database disk or quota full".into(),
        126 | 145 | 1034 | 1194 | 1195 | 1712 | 1877 => {
            "database corrupt: preserve it for the owner".into()
        }
        1053 | 1152 | 1158..=1161 | 1927 | 4031 => format!("{LOST}: {}", db.message),
        _ => db
            .message
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect(),
    }
}

/// Ends the running query when the request's time is up. Closing the
/// connection wouldn't, and a script can lift MySQL's own limit with a hint.
struct Watch {
    stop: Option<mpsc::Sender<()>>,
    done: Option<std::thread::JoinHandle<bool>>,
}
impl Watch {
    fn start(opts: &Opts, id: u32, time: Duration) -> DatabaseResult<Self> {
        let (stop, wait) = mpsc::channel::<()>();
        let opts = OptsBuilder::from_opts(opts.clone())
            .init(Vec::<String>::new())
            .tcp_connect_timeout(Some(CANCEL))
            .read_timeout(Some(CANCEL))
            .write_timeout(Some(CANCEL));
        let done = std::thread::Builder::new()
            .name("db-watch".into())
            .spawn(move || {
                if !matches!(wait.recv_timeout(time), Err(mpsc::RecvTimeoutError::Timeout)) {
                    return false;
                }
                // A user may end its own queries.
                if Conn::new(opts).and_then(|mut c| c.query_drop(format!("KILL QUERY {id}"))).is_err() {
                    eprintln!("database: a query past its time could not be ended; MySQL may still be running it");
                }
                true
            })
            .map_err(|_| "database watch unavailable")?;
        Ok(Self {
            stop: Some(stop),
            done: Some(done),
        })
    }
    /// Whether the time ran out. The query was ended before this answers.
    fn fired(mut self) -> bool {
        self.stop.take();
        self.done.take().is_some_and(|d| d.join().unwrap_or(false))
    }
}

struct Link {
    server: Arc<Server>,
    conn: Conn,
    /// How to connect as this resource, for the watch.
    opts: Opts,
    /// A transaction was begun and its end not seen.
    open: bool,
}

fn reads(kind: &str) -> bool {
    matches!(kind, "all" | "one" | "scalar")
}

fn said(sql: &str) -> String {
    sql.chars()
        .take(80)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl store::Store for Link {
    fn perform(&mut self, settings: &Settings, ticket: &Ticket) -> DatabaseResult<Answer> {
        if self.server.shared && ticket.queries.iter().any(|q| !q.mysql) {
            return Err("this resource's database is the shared MySQL one ([database] mysql): use the MySQL names (MySQL.*, exports.oxmysql), not db.*".into());
        }
        let statements = ticket
            .queries
            .iter()
            .map(|q| {
                // With MySQL names, `@total` that no value is given for is a
                // user variable, as it was written.
                let given = |key: &str| q.params.contains_key(key);
                let given: Option<&dyn Fn(&str) -> bool> =
                    if q.mysql { Some(&given) } else { None };
                my_sql::read(&q.sql, given).map_err(|why| format!("{why} [{}]", said(&q.sql)))
            })
            .collect::<DatabaseResult<Vec<_>>>()?;
        if statements.len() > 1 && statements.iter().any(|s| s.ends) {
            return Err("MySQL commits at CREATE, ALTER, DROP, RENAME and TRUNCATE: send each in a call of its own".into());
        }
        let only_reads = !ticket.transaction && ticket.queries.iter().all(|q| reads(&q.kind));
        let begin = if only_reads {
            "START TRANSACTION READ ONLY"
        } else {
            "START TRANSACTION"
        };
        let Self {
            server,
            conn,
            opts,
            open,
        } = self;
        // Nothing of the request has been sent before this: a connection that
        // died while it waited (MySQL was restarted) is made again. The reset
        // forgets what the last request left in the session.
        if let Err(e) = conn.reset() {
            if !lost(&e) {
                return Err(err(e));
            }
            (*conn, *opts) = server.reach(settings, &ticket.file)?;
        }
        conn.query_drop(begin).map_err(err)?;
        *open = true;
        let watch = Watch::start(
            opts,
            conn.connection_id(),
            Duration::from_millis(settings.run_ms),
        )?;
        let mut result = Ok(Answer::Count(0));
        for (query, statement) in ticket.queries.iter().zip(&statements) {
            result = execute(conn, settings, query, statement)
                .map_err(|why| format!("{why} [{}]", said(&query.sql)));
            if result.is_err() {
                break;
            }
        }
        if watch.fired() {
            return Err("database query timeout".into());
        }
        let result = result?;
        match conn.query_drop("COMMIT") {
            Ok(()) => *open = false,
            // It answered that it refused: a deadlock, a conflict. The
            // transaction is rolled back; `abandon` makes sure of it.
            Err(e @ mysql::Error::MySqlError(_)) => return Err(err(e)),
            Err(_) => return Err("database commit outcome unknown; reconcile before retry".into()),
        }
        Ok(if ticket.transaction {
            Answer::Committed
        } else {
            result
        })
    }
    fn idle(&self) -> bool {
        !self.open
    }
    fn abandon(&mut self) {
        // Closing the connection, right after this, rolls back too.
        if self.open {
            let _ = self.conn.query_drop("ROLLBACK");
        }
    }
}

/// A parameter as the type it is. A whole Lua number is sent as a whole
/// number: `LIMIT ?` takes no other.
fn param(value: &SqlValue) -> DatabaseResult<Value> {
    Ok(match value {
        SqlValue::Null => Value::NULL,
        SqlValue::Integer(n) => Value::Int(*n),
        SqlValue::Real(n) if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 => {
            Value::Int(*n as i64)
        }
        SqlValue::Real(n) => Value::Double(*n),
        SqlValue::Text(s) => Value::Bytes(s.clone().into_bytes()),
        SqlValue::Blob(_) => return Err("no blobs".into()),
    })
}

fn execute(
    conn: &mut Conn,
    settings: &Settings,
    query: &Query,
    read: &my_sql::Statement,
) -> DatabaseResult<Answer> {
    let distinct: std::collections::BTreeSet<&String> = read.keys.iter().collect();
    if !query.mysql && distinct.len() != query.params.len() {
        return Err("database parameter count".into());
    }
    // MySQL names bind what is missing as NULL, as with SQLite files.
    let params = read
        .keys
        .iter()
        .map(|key| match query.params.get(key) {
            Some(value) => param(value),
            None if query.mysql => Ok(Value::NULL),
            None => Err("missing database parameter".into()),
        })
        .collect::<DatabaseResult<Vec<_>>>()?;
    let statement = conn.prep(&read.sql).map_err(err)?;
    if usize::from(statement.num_params()) != params.len() {
        return Err("database parameter count".into());
    }
    let columns = statement.columns();
    let kind = query.kind.as_str();
    let mysql = query.mysql;
    // MySQL's query, prepare and rawExecute can be either reads or writes.
    let flexible = matches!(kind, "query" | "prepare" | "rawExecute");
    let read_rows = reads(kind) || (flexible && !columns.is_empty());
    if read_rows {
        if columns.is_empty() {
            return Err("use db.run for writes".into());
        }
        let names: std::collections::BTreeSet<_> = columns.iter().map(|c| c.name_str()).collect();
        if !(mysql && kind == "scalar") && names.len() != columns.len() {
            return Err("use distinct column aliases".into());
        }
        if !mysql && kind == "scalar" && columns.len() != 1 {
            return Err("scalar expects one column".into());
        }
    }
    let params = if params.is_empty() {
        Params::Empty
    } else {
        Params::Positional(params)
    };
    let mut rows = conn.exec_iter(&statement, params).map_err(err)?;
    if !read_rows {
        let mut id = None;
        for row in rows.by_ref() {
            let row = row.map_err(err)?;
            if id.is_none() && kind == "insert" {
                id = Some(cell(&row, 0, false)?.0);
            }
        }
        drop(rows);
        let changed = i64::try_from(conn.affected_rows()).unwrap_or(i64::MAX);
        // As MySQL answers: the first new row's id, 0 when there was none.
        let new_id = i64::try_from(conn.last_insert_id()).unwrap_or(0);
        if flexible {
            return Ok(Answer::One(Some(vec![
                (
                    "affectedRows".into(),
                    Cell::Plain(SqlValue::Integer(changed)),
                ),
                ("insertId".into(), Cell::Plain(SqlValue::Integer(new_id))),
            ])));
        }
        return Ok(Answer::Count(match id {
            Some(Cell::Plain(SqlValue::Integer(id))) => id,
            Some(_) => return Err(
                "db.insert answers a whole number: put the id first in RETURNING, or use db.run"
                    .into(),
            ),
            None if kind == "insert" => new_id,
            None => changed,
        }));
    }
    let mut left = settings.bytes;
    let mut out: Vec<Vec<(String, Cell)>> = vec![];
    for row in rows.by_ref() {
        let row = row.map_err(err)?;
        if out.len() >= settings.rows || (!out.is_empty() && kind != "all" && !flexible) {
            return Err("too many rows".into());
        }
        let mut line = Vec::with_capacity(columns.len());
        for (i, column) in columns.iter().enumerate() {
            let (value, size) = cell(&row, i, mysql)?;
            let name = column.name_str().into_owned();
            left = left
                .checked_sub(size + name.len() + 8)
                .ok_or("answer too large")?;
            line.push((name, value));
            if mysql && kind == "scalar" {
                break;
            }
        }
        out.push(line);
        // MySQL names take the first row and leave the others.
        if mysql && matches!(kind, "scalar" | "one") {
            break;
        }
    }
    Ok(match kind {
        "scalar" => Answer::Scalar(
            out.pop()
                .and_then(|mut r| r.pop())
                .map_or(Cell::Plain(SqlValue::Null), |(_, v)| v),
        ),
        "prepare" if out.len() == 1 && columns.len() == 1 => Answer::Scalar(
            out.pop()
                .and_then(|mut r| r.pop())
                .map_or(Cell::Plain(SqlValue::Null), |(_, v)| v),
        ),
        "prepare" | "one" if out.len() <= 1 => Answer::One(out.pop()),
        _ => Answer::Rows(out),
    })
}

const ODD: &str = "unexpected database value";

fn text(raw: &[u8]) -> DatabaseResult<(Cell, usize)> {
    let text = std::str::from_utf8(raw).map_err(|_| ODD)?;
    Ok((Cell::Plain(SqlValue::Text(text.to_owned())), text.len()))
}

/// `DECIMAL`, which `SUM` of whole numbers also answers: a whole number when
/// it is one, else the nearest float. A whole one too large for that is text.
fn decimal(text: &str) -> Option<SqlValue> {
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    let digits = whole.strip_prefix('-').unwrap_or(whole);
    if digits.is_empty()
        || !digits.bytes().all(|c| c.is_ascii_digit())
        || !part.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    if part.bytes().any(|c| c != b'0') {
        return text.parse().ok().map(SqlValue::Real);
    }
    Some(
        whole
            .parse()
            .map_or_else(|_| SqlValue::Text(whole.to_owned()), SqlValue::Integer),
    )
}

/// A date and time as SQLite files keep them: UTC, without trailing zeros.
fn moment(date: (u16, u8, u8), h: u8, m: u8, s: u8, us: u32) -> String {
    let (year, month, day) = date;
    let mut text = format!("{year:04}-{month:02}-{day:02} {h:02}:{m:02}:{s:02}");
    if us != 0 {
        text.push_str(format!(".{us:06}").trim_end_matches('0'));
    }
    text
}

fn cell(row: &Row, i: usize, mysql: bool) -> DatabaseResult<(Cell, usize)> {
    let (Some(column), Some(value)) = (row.columns_ref().get(i), row.as_ref(i)) else {
        return Err(ODD.into());
    };
    decode(column, value, mysql)
}

fn decode(column: &Column, value: &Value, mysql: bool) -> DatabaseResult<(Cell, usize)> {
    use ColumnType::*;
    let kind = column.column_type();
    let plain = |value| Ok((Cell::Plain(value), 8));
    // BOOLEAN is TINYINT(1).
    let flag = kind == MYSQL_TYPE_TINY && column.column_length() == 1;
    match value {
        Value::NULL => plain(SqlValue::Null),
        Value::Int(n) if flag => Ok((Cell::Flag(*n != 0), 8)),
        Value::UInt(n) if flag => Ok((Cell::Flag(*n != 0), 8)),
        Value::Int(n) => plain(SqlValue::Integer(*n)),
        Value::UInt(n) => match i64::try_from(*n) {
            Ok(n) => plain(SqlValue::Integer(n)),
            Err(_) => text(n.to_string().as_bytes()),
        },
        Value::Float(n) => plain(SqlValue::Real(f64::from(*n))),
        Value::Double(n) => plain(SqlValue::Real(*n)),
        Value::Date(year, month, day, ..)
            if matches!(kind, MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE) =>
        {
            text(format!("{year:04}-{month:02}-{day:02}").as_bytes())
        }
        Value::Date(year, month, day, h, m, s, us) => {
            let at = moment((*year, *month, *day), *h, *m, *s, *us);
            if !mysql {
                return text(at.as_bytes());
            }
            // MySQL names answer milliseconds since 1970, as with SQLite files.
            // A zero date is no time at all.
            if *year == 0 || *month == 0 || *day == 0 {
                return plain(SqlValue::Null);
            }
            Ok((typed::Declared::Utc.read(SqlValue::Text(at))?, 8))
        }
        Value::Time(minus, days, h, m, s, us) => {
            let mut at = format!(
                "{}{:02}:{m:02}:{s:02}",
                if *minus { "-" } else { "" },
                days * 24 + u32::from(*h)
            );
            if *us != 0 {
                at.push_str(format!(".{us:06}").trim_end_matches('0'));
            }
            text(at.as_bytes())
        }
        Value::Bytes(raw) => match kind {
            MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => {
                plain(decimal(std::str::from_utf8(raw).map_err(|_| ODD)?).ok_or(ODD)?)
            }
            MYSQL_TYPE_BIT if raw.len() <= 8 => plain(SqlValue::Integer(
                raw.iter().fold(0u64, |n, b| n << 8 | u64::from(*b)) as i64,
            )),
            MYSQL_TYPE_JSON => text(raw),
            MYSQL_TYPE_GEOMETRY | MYSQL_TYPE_VECTOR | MYSQL_TYPE_BIT => {
                Err(format!("cast the {} column to text", column.name_str()))
            }
            // The character set `binary`: BLOB, BINARY and VARBINARY.
            _ if column.character_set() == 63
                && !column
                    .flags()
                    .intersects(ColumnFlags::ENUM_FLAG | ColumnFlags::SET_FLAG) =>
            {
                Err("no blobs".into())
            }
            _ => text(raw),
        },
    }
}

#[cfg(test)]
#[path = "my_tests.rs"]
mod tests;
