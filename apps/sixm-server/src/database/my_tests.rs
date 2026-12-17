//! Against a real MySQL or MariaDB server: `SIXM_TEST_MYSQL` is the address of
//! a user that may make databases starting with its database's name, and
//! users (`mysql://root:password@127.0.0.1/sixm` on a server of its own).
//! Without it those tests do nothing but say so; with
//! `SIXM_TEST_MYSQL_REQUIRED` they fail.
use super::*;
use mysql::prelude::FromRow;

fn column(kind: ColumnType, length: u32, charset: u16) -> Column {
    Column::new(kind)
        .with_name(b"c")
        .with_column_length(length)
        .with_character_set(charset)
}

#[test]
fn values_read_as_they_were_written() {
    for (text, want) in [
        ("0", Some(SqlValue::Integer(0))),
        ("250.00", Some(SqlValue::Integer(250))),
        ("-50000", Some(SqlValue::Integer(-50_000))),
        ("-1.25", Some(SqlValue::Real(-1.25))),
        ("0.0005", Some(SqlValue::Real(0.0005))),
        (
            "100000000000000000000",
            Some(SqlValue::Text("100000000000000000000".into())),
        ),
        ("1e5", None),
        ("", None),
    ] {
        assert_eq!(decimal(text), want, "{text}");
    }
    assert_eq!(moment((2026, 12, 16), 3, 0, 0, 0), "2026-12-16 03:00:00");
    assert_eq!(
        moment((1999, 12, 31), 23, 59, 59, 999_999),
        "1999-12-31 23:59:59.999999"
    );
    assert_eq!(
        moment((2000, 1, 1), 0, 0, 1, 500_000),
        "2000-01-01 00:00:01.5"
    );
    let read = |c: Column, v: Value, mysql: bool| match decode(&c, &v, mysql) {
        Ok((Cell::Plain(v), _)) => Ok(v),
        Ok((Cell::Flag(b), _)) => Ok(SqlValue::Text(format!("flag {b}"))),
        Err(e) => Err(e),
    };
    use ColumnType::*;
    let utf8 = 45;
    let flag = |n| read(column(MYSQL_TYPE_TINY, 1, 63), Value::Int(n), false);
    assert_eq!(flag(1), Ok(SqlValue::Text("flag true".into())));
    assert_eq!(flag(0), Ok(SqlValue::Text("flag false".into())));
    assert_eq!(
        read(column(MYSQL_TYPE_TINY, 4, 63), Value::Int(1), false),
        Ok(SqlValue::Integer(1))
    );
    assert_eq!(
        read(
            column(MYSQL_TYPE_LONGLONG, 20, 63),
            Value::UInt(u64::MAX),
            false
        ),
        Ok(SqlValue::Text(u64::MAX.to_string()))
    );
    let at = Value::Date(2026, 12, 16, 3, 0, 0, 0);
    assert_eq!(
        read(column(MYSQL_TYPE_DATETIME, 19, 63), at.clone(), false),
        Ok(SqlValue::Text("2026-12-16 03:00:00".into()))
    );
    // MySQL names answer milliseconds since 1970, as with SQLite files.
    assert_eq!(
        read(column(MYSQL_TYPE_DATETIME, 19, 63), at.clone(), true),
        Ok(SqlValue::Integer(1_797_390_000_000))
    );
    assert_eq!(
        read(
            column(MYSQL_TYPE_TIMESTAMP, 19, 63),
            Value::Date(0, 0, 0, 0, 0, 0, 0),
            true
        ),
        Ok(SqlValue::Null)
    );
    assert_eq!(
        read(column(MYSQL_TYPE_DATE, 10, 63), at, true),
        Ok(SqlValue::Text("2026-12-16".into()))
    );
    assert_eq!(
        read(
            column(MYSQL_TYPE_TIME, 10, 63),
            Value::Time(true, 1, 2, 3, 4, 0),
            false
        ),
        Ok(SqlValue::Text("-26:03:04".into()))
    );
    assert_eq!(
        read(
            column(MYSQL_TYPE_NEWDECIMAL, 12, 63),
            Value::Bytes(b"1.25".to_vec()),
            false
        ),
        Ok(SqlValue::Real(1.25))
    );
    assert_eq!(
        read(column(MYSQL_TYPE_BIT, 1, 63), Value::Bytes(vec![1]), false),
        Ok(SqlValue::Integer(1))
    );
    assert_eq!(
        read(
            column(MYSQL_TYPE_JSON, 0, 63),
            Value::Bytes(b"{\"k\": [1]}".to_vec()),
            false
        ),
        Ok(SqlValue::Text("{\"k\": [1]}".into()))
    );
    assert_eq!(
        read(
            column(MYSQL_TYPE_VAR_STRING, 64, utf8),
            Value::Bytes("é😀".as_bytes().to_vec()),
            false
        ),
        Ok(SqlValue::Text("é😀".into()))
    );
    assert_eq!(
        read(
            column(MYSQL_TYPE_BLOB, 65535, 63),
            Value::Bytes(vec![0]),
            false
        ),
        Err("no blobs".into())
    );
    assert!(
        read(
            column(MYSQL_TYPE_GEOMETRY, 0, 63),
            Value::Bytes(vec![0]),
            false
        )
        .unwrap_err()
        .starts_with("cast the")
    );
    assert_eq!(param(&SqlValue::Real(3.0)).unwrap(), Value::Int(3));
    assert_eq!(param(&SqlValue::Real(0.5)).unwrap(), Value::Double(0.5));
}

#[test]
fn an_address_is_checked_and_never_shown() {
    let new = |url: &str| Mysql::new(&pg::Url(url.into()), None);
    for bad in [
        "nonsense",
        "mysql://user:hunter2@host",
        "mysql://host/db",
        "mysql://user:hunter2@host:port/db",
        "mysql://u:hunter2@h/a-b",
        "postgres://u:hunter2@h/d",
        "mysql://u:hunter2@h/d?no_such_thing=1",
    ] {
        let why = new(bad).err().unwrap_or_else(|| panic!("{bad} was taken"));
        assert!(!why.contains("hunter2"), "{why}");
    }
    let tls = |url: &str| new(url).ok().unwrap().0.owner.get_ssl_opts().is_some();
    for local in [
        "mysql://u:p@localhost/d",
        "mysql://u:p@127.0.0.1:3307/d",
        "mariadb://u:p@[::1]/d",
    ] {
        assert!(!tls(local), "{local}");
    }
    // Over a network it is TLS, unless the owner says otherwise.
    assert!(tls("mysql://u:p@db.example.com/d"));
    assert!(tls("MariaDB://u:p@10.0.0.2/d"));
    assert!(!tls("mysql://u:p@10.0.0.2/d?sslmode=disable"));
    let Mysql(server) = new("mysql://u:hunter2@db.example.com:3307/sixm?sslmode=disable")
        .ok()
        .unwrap();
    assert_eq!(
        (
            server.prefix.as_str(),
            server.owner.get_tcp_port(),
            server.owner.get_db_name()
        ),
        ("sixm", 3307, None)
    );
    let settings = Settings {
        url: Some(pg::Url("mysql://u:hunter2@h/d".into())),
        ..Settings::default()
    };
    assert!(!format!("{settings:?}").contains("hunter2"));
    assert_eq!(settings.dialect(), "mysql");
    assert_eq!(
        Settings {
            url: Some(pg::Url("postgres://u:p@h/d".into())),
            ..Settings::default()
        }
        .dialect(),
        "postgres"
    );
    assert_eq!(Settings::default().dialect(), "sqlite");
}

#[test]
fn every_resource_and_group_has_its_own_names() {
    let (database, user) = names("shop.db", "city").unwrap();
    assert_eq!(database, "city_res_shop");
    assert_eq!(names("group.shop.db", "city").unwrap().0, "city_group_shop");
    assert_ne!(
        names("group_shop.db", "city"),
        names("group.shop.db", "city")
    );
    assert_ne!(names("shop.db", "town").unwrap().1, user);
    // MySQL takes 32 characters for a user.
    assert!(user.len() <= 32 && user.starts_with("sixm_"), "{user}");
    assert!(names(&format!("{}.db", "a".repeat(60)), "city").is_err());
    // `_` is any character in a GRANT, unless it is written \_.
    assert_eq!(exactly("city_res_a-b"), "`city\\_res\\_a-b`");
}

#[test]
fn a_user_has_only_its_own_database() {
    let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let usage = "GRANT USAGE ON *.* TO `sixm_x`@`%`";
    let own = "GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, REFERENCES, INDEX, ALTER ON `city\\_res\\_shop`.* TO `sixm_x`@`%`";
    assert!(rights_ok(&lines(&[usage, own]), "city_res_shop"));
    // As MariaDB writes them.
    assert!(rights_ok(
        &lines(&[
            "GRANT USAGE ON *.* TO `sixm_x`@`%` IDENTIFIED BY PASSWORD '*AB' WITH MAX_USER_CONNECTIONS 4",
            own
        ]),
        "city_res_shop"
    ));
    for bad in [
        vec![usage],
        vec![
            usage,
            own,
            "GRANT SELECT ON `city\\_res\\_bank`.* TO `sixm_x`@`%`",
        ],
        vec!["GRANT SELECT ON *.* TO `sixm_x`@`%`", own],
        vec![
            usage,
            "GRANT ALL PRIVILEGES ON `city\\_res\\_shop`.* TO `sixm_x`@`%`",
        ],
        vec![
            usage,
            "GRANT SELECT ON `city\\_res\\_shop`.* TO `sixm_x`@`%` WITH GRANT OPTION",
        ],
        vec![usage, "GRANT SELECT ON `city%`.* TO `sixm_x`@`%`"],
        vec![usage, own, "GRANT `admin`@`%` TO `sixm_x`@`%`"],
        vec![usage, own, "GRANT FILE ON *.* TO `sixm_x`@`%`"],
    ] {
        assert!(!rights_ok(&lines(&bad), "city_res_shop"), "{bad:?}");
    }
}

#[test]
fn a_session_reads_text_as_my_sql_does() {
    let plain = "SET NAMES utf8mb4, time_zone = '+00:00'";
    assert_eq!(session("STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION"), plain);
    assert_eq!(session(""), plain);
    assert_eq!(
        session("ANSI_QUOTES,STRICT_ALL_TABLES,NO_BACKSLASH_ESCAPES"),
        format!("{plain}, sql_mode = 'STRICT_ALL_TABLES'")
    );
    assert_eq!(session("ANSI"), format!("{plain}, sql_mode = ''"));
    assert_eq!(
        without("mysql://h/d?a=1&sslmode=disable&b=2", "sslmode=disable"),
        ("mysql://h/d?a=1&b=2".into(), true)
    );
    assert_eq!(
        without("mysql://h/d?sslmode=disable", "sslmode=disable"),
        ("mysql://h/d".into(), true)
    );
    assert_eq!(
        without("mysql://h/d", "sslmode=disable"),
        ("mysql://h/d".into(), false)
    );
}

#[test]
fn an_unusable_mysql_address_disables_the_database() {
    let settings = Settings {
        url: Some(pg::Url("mysql://nonsense".into())),
        ..Settings::default()
    };
    let engine = Engine::new(PathBuf::new(), settings);
    assert!(!engine.settings.enabled, "it fell back to SQLite files");
    let settings = Settings {
        url: Some(pg::Url("mysql://u:p@localhost/d".into())),
        ..Settings::default()
    };
    let engine = Engine::new(PathBuf::new(), settings);
    assert!(engine.daily.is_none());
    assert!(engine.owner_console()("db backup").contains("mysqldump"));
}

struct Live {
    url: String,
    engine: Engine,
}

/// A server whose resources are this test's own: each uses its own names.
fn server(change: impl FnOnce(&mut Settings)) -> Option<Live> {
    let Ok(url) = std::env::var("SIXM_TEST_MYSQL") else {
        assert!(
            std::env::var_os("SIXM_TEST_MYSQL_REQUIRED").is_none(),
            "SIXM_TEST_MYSQL is not set"
        );
        eprintln!("skipped: SIXM_TEST_MYSQL is not set");
        return None;
    };
    let mut settings = Settings {
        url: Some(pg::Url(url.clone())),
        ..Settings::default()
    };
    change(&mut settings);
    let engine = Engine::new(PathBuf::new(), settings);
    assert!(engine.settings.enabled);
    Some(Live { url, engine })
}

impl Live {
    /// As the owner, outside the engine.
    fn owner<T: FromRow>(&self, sql: &str) -> Vec<T> {
        let Mysql(server) = Mysql::new(&pg::Url(self.url.clone()), None).ok().unwrap();
        let mut conn = Conn::new(server.owner.clone()).unwrap();
        conn.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    }
    fn prefix(&self) -> String {
        let Mysql(server) = Mysql::new(&pg::Url(self.url.clone()), None).ok().unwrap();
        server.prefix.clone()
    }
    fn clean(&self, files: &[&str]) {
        for file in files {
            let (database, user) = names(file, &self.prefix()).unwrap();
            self.owner::<String>(&format!("DROP DATABASE IF EXISTS {}", quote(&database)));
            self.owner::<String>(&format!("DROP USER IF EXISTS '{user}'@'%'"));
        }
    }
    /// Closes the connections of a resource's user, as a restart of MySQL would.
    fn end(&self, user: &str) {
        let ids: Vec<u64> = self.owner(&format!(
            "SELECT ID FROM information_schema.PROCESSLIST WHERE USER = '{user}'"
        ));
        for id in ids {
            self.owner::<String>(&format!("KILL CONNECTION {id}"));
        }
    }
    fn send(
        &self,
        name: &str,
        kind: &str,
        mysql: bool,
        list: &[(&str, Vec<SqlValue>)],
    ) -> DatabaseResult<Answer> {
        let (reply, answer) = mpsc::channel();
        self.engine.pending.fetch_add(1, Ordering::AcqRel);
        let batch = kind == "transaction";
        let queries = list
            .iter()
            .map(|(sql, values)| {
                let mut q = query(
                    if batch { "run" } else { kind },
                    (*sql).into(),
                    None,
                    &self.engine.settings,
                )
                .unwrap();
                q.params = values
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(i, v)| ((i + 1).to_string(), v))
                    .collect();
                q.mysql = mysql;
                q
            })
            .collect();
        // As a script's call would be sent; `group.x` is a group's by its own name.
        let file = self
            .engine
            .settings
            .file(name)
            .unwrap_or_else(|_| format!("{name}.db"));
        let lane = owner::shard(&file);
        let ticket = Ticket {
            _admission: None,
            _write: None,
            owner: name.into(),
            transaction: batch,
            at: Instant::now(),
            file,
            queries,
            reply,
        };
        self.engine.tx[lane]
            .send(Work::Request(ticket))
            .ok()
            .unwrap();
        answer.recv_timeout(Duration::from_secs(20)).unwrap()
    }
    fn ask(
        &self,
        name: &str,
        kind: &str,
        sql: &str,
        values: &[SqlValue],
    ) -> DatabaseResult<Answer> {
        self.send(name, kind, false, &[(sql, values.to_vec())])
    }
    fn run(&self, name: &str, sql: &str) -> i64 {
        match self.ask(name, "run", sql, &[]) {
            Ok(Answer::Count(n)) => n,
            Ok(_) => panic!("{sql}: not a count"),
            Err(e) => panic!("{sql}: {e}"),
        }
    }
    fn value(&self, name: &str, sql: &str, values: &[SqlValue]) -> SqlValue {
        match self.ask(name, "scalar", sql, values) {
            Ok(Answer::Scalar(Cell::Plain(v))) => v,
            Ok(Answer::Scalar(Cell::Flag(b))) => SqlValue::Text(format!("flag {b}")),
            Ok(_) => panic!("{sql}: not a value"),
            Err(e) => panic!("{sql}: {e}"),
        }
    }
    fn refused(&self, name: &str, kind: &str, sql: &str) -> String {
        self.ask(name, kind, sql, &[])
            .err()
            .unwrap_or_else(|| panic!("{kind} took {sql}"))
    }
}
fn int(n: i64) -> SqlValue {
    SqlValue::Integer(n)
}
fn str(s: &str) -> SqlValue {
    SqlValue::Text(s.into())
}

#[test]
fn mysql_saves_and_reads_what_scripts_use() {
    let Some(s) = server(|_| {}) else { return };
    s.clean(&["t-values.db"]);
    let n = "t-values";
    s.run(
        n,
        "CREATE TABLE a(id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(64) UNIQUE, cash BIGINT, part DOUBLE, on_duty BOOLEAN, \
         at DATETIME(3), day DATE, data JSON, rate DECIMAL(10,2), big BIGINT UNSIGNED, raw VARBINARY(8))",
    );
    let row = [
        str("é😀'; DROP TABLE a; --"),
        int(250),
        SqlValue::Real(0.5),
        int(1),
        str("2026-12-16 03:00:00.25"),
        str("2026-12-16"),
        str("{\"k\": [1]}"),
        SqlValue::Real(1.25),
        str("18446744073709551615"),
        str("x"),
    ];
    let sql = "INSERT INTO a(name, cash, part, on_duty, at, day, data, rate, big, raw) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";
    assert!(matches!(
        s.ask(n, "insert", sql, &row),
        Ok(Answer::Count(1))
    ));
    for (column, want) in [
        ("name", row[0].clone()),
        ("cash", int(250)),
        ("part", SqlValue::Real(0.5)),
        ("on_duty", str("flag true")),
        ("at", str("2026-12-16 03:00:00.25")),
        ("day", str("2026-12-16")),
        ("rate", SqlValue::Real(1.25)),
        ("big", str("18446744073709551615")),
        ("sum(cash)", int(250)),
        ("count(*)", int(1)),
        ("NULL", SqlValue::Null),
        ("CAST(raw AS CHAR)", str("x")),
    ] {
        let group = if column.contains('(') { "" } else { " LIMIT 1" };
        assert_eq!(
            s.value(n, &format!("SELECT {column} FROM a{group}"), &[]),
            want,
            "{column}"
        );
    }
    // MySQL writes JSON its own way; MariaDB keeps the text.
    let SqlValue::Text(data) = s.value(n, "SELECT data FROM a", &[]) else {
        panic!("json")
    };
    assert!(data.replace(' ', "") == "{\"k\":[1]}", "{data}");
    assert!(
        s.refused(n, "scalar", "SELECT raw FROM a")
            .starts_with("no blobs")
    );
    // A whole Lua number that arrives as a float still fits a whole column and LIMIT.
    assert!(
        s.ask(
            n,
            "run",
            "UPDATE a SET cash = cash + ? WHERE name = ?",
            &[SqlValue::Real(50.0), row[0].clone()]
        )
        .is_ok()
    );
    assert_eq!(
        s.value(
            n,
            "SELECT cash FROM a WHERE id = ? LIMIT ?",
            &[int(1), SqlValue::Real(1.0)]
        ),
        int(300)
    );
    let Ok(Answer::One(Some(line))) = s.ask(n, "one", "SELECT id, cash FROM a", &[]) else {
        panic!()
    };
    assert_eq!(
        line.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["id", "cash"]
    );
    assert!(matches!(
        s.ask(n, "one", "SELECT id FROM a WHERE id = 9", &[]),
        Ok(Answer::One(None))
    ));
    assert_eq!(
        s.value(n, "SELECT id FROM a WHERE id = 9", &[]),
        SqlValue::Null
    );
    // Named and numbered parameters, and a statement that ends in `;`.
    assert_eq!(
        s.value(n, "SELECT CONCAT(?2, ?1);", &[int(1), int(5)]),
        str("51")
    );
    // The session is UTF-8 with 4 bytes, in UTC.
    assert_eq!(s.value(n, "SELECT @@session.time_zone", &[]), str("+00:00"));
    assert_eq!(
        s.value(n, "SELECT @@character_set_connection", &[]),
        str("utf8mb4")
    );
    assert_eq!(s.value(n, "SELECT DEFAULT_CHARACTER_SET_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = DATABASE()", &[]), str("utf8mb4"));
}

#[test]
fn mysql_inserts_answer_the_new_id() {
    let Some(s) = server(|_| {}) else { return };
    s.clean(&["t-insert.db"]);
    let n = "t-insert";
    s.run(n, "CREATE TABLE a(id INT AUTO_INCREMENT PRIMARY KEY, v VARCHAR(8) UNIQUE, hits INT DEFAULT 0)");
    s.run(n, "CREATE TABLE plain(v TEXT)");
    let id = |sql: &str| match s.ask(n, "insert", sql, &[]) {
        Ok(Answer::Count(id)) => Ok(id),
        Ok(_) => panic!(),
        Err(e) => Err(e),
    };
    assert_eq!(id("INSERT INTO a(v) VALUES('x')"), Ok(1));
    // Several rows: the first one's, as MySQL answers.
    assert_eq!(id("INSERT INTO a(v) VALUES('p'),('q')"), Ok(2));
    // Not the id of an earlier save.
    assert_eq!(id("INSERT INTO plain VALUES('x')"), Ok(0));
    assert_eq!(s.value(n, "SELECT LAST_INSERT_ID()", &[]), int(0));
    assert_eq!(id("INSERT IGNORE INTO a(v) VALUES('x')"), Ok(0));
    // An update answers the row's id, as MySQL itself does.
    assert_eq!(
        id("INSERT INTO a(v) VALUES('x') ON DUPLICATE KEY UPDATE hits = hits + 1"),
        Ok(1)
    );
    assert_eq!(s.value(n, "SELECT hits FROM a WHERE v = 'x'", &[]), int(1));
    assert_eq!(
        s.run(
            n,
            "INSERT INTO a(v) VALUES('x') ON DUPLICATE KEY UPDATE hits = hits + 1"
        ),
        2,
        "MySQL counts an update as 2"
    );
    assert_eq!(s.run(n, "REPLACE INTO a(id, v) VALUES(1, 'y')"), 2);
    s.run(n, "TRUNCATE a");
    assert_eq!(
        id("INSERT INTO a(v) VALUES('z')"),
        Ok(1),
        "TRUNCATE starts the counter again"
    );
}

#[test]
fn mysql_keeps_resources_apart() {
    let Some(s) = server(|c| {
        drop(
            c.groups
                .insert("t-eco".into(), vec!["t-bank".into(), "t-shops".into()]),
        )
    }) else {
        return;
    };
    s.clean(&["t-one.db", "t-two.db", "group.t-eco.db"]);
    s.run("t-one", "CREATE TABLE secret(v TEXT)");
    s.run("t-one", "INSERT INTO secret VALUES('mine')");
    s.run("t-two", "CREATE TABLE own(v TEXT)");
    let not = "database action not permitted";
    let other = format!("`{}_res_t-one`", s.prefix());
    for sql in [
        format!("SELECT v FROM {other}.secret"),
        "SELECT authentication_string FROM mysql.user".into(),
    ] {
        let why = s.refused("t-two", "scalar", &sql);
        assert!(why.starts_with(not), "{sql}: {why}");
    }
    assert_eq!(
        s.value(
            "t-two",
            "SELECT LOAD_FILE('/etc/hostname') IS NOT NULL",
            &[]
        ),
        int(0)
    );
    for sql in [
        format!("UPDATE {other}.secret SET v = 'x'"),
        format!("DROP TABLE {other}.secret"),
        format!("CREATE TABLE {other}.a(b INT)"),
        "CREATE DATABASE elsewhere".into(),
        "SET autocommit = 1".into(),
        "COMMIT".into(),
        "GRANT ALL ON own TO PUBLIC".into(),
        "SELECT 1 INTO OUTFILE '/tmp/x'".into(),
        "CREATE TEMPORARY TABLE t(a INT)".into(),
    ] {
        let why = s.refused("t-two", "run", &sql);
        assert!(why.starts_with(not), "{sql}: {why}");
    }
    assert!(
        s.refused("t-two", "all", "SELECT * FROM secret")
            .contains("doesn't exist")
    );
    assert!(
        s.refused("t-two", "run", "SELECT 1; DROP TABLE own")
            .starts_with("one statement per call")
    );
    assert_eq!(s.value("t-one", "SELECT v FROM secret", &[]), str("mine"));
    // Other databases are out of sight.
    assert_eq!(
        s.value(
            "t-two",
            "SELECT count(*) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME LIKE '%t-one%'",
            &[]
        ),
        int(0)
    );
    // The members of a group share one.
    assert_eq!(
        s.engine.settings.file("t-bank"),
        Ok("group.t-eco.db".into())
    );
    s.run("group.t-eco", "CREATE TABLE IF NOT EXISTS ledger(v INT)");
    assert_eq!(
        s.value("group.t-eco", "SELECT count(*) FROM ledger", &[]),
        int(0)
    );
    // Rights given by hand afterwards stop the resource.
    let user = names("t-two.db", &s.prefix()).unwrap().1;
    s.owner::<String>(&format!("GRANT SELECT ON {other}.* TO '{user}'@'%'"));
    s.end(&user);
    let why = s.refused("t-two", "scalar", "SELECT 1");
    assert!(why.contains("rights a resource must not have"), "{why}");
}

#[test]
fn mysql_transactions_are_all_or_nothing() {
    let Some(s) = server(|_| {}) else { return };
    s.clean(&["t-batch.db"]);
    let n = "t-batch";
    s.run(n, "CREATE TABLE a(v INT UNIQUE) ENGINE=InnoDB");
    let add = |values: &[i64]| {
        s.send(
            n,
            "transaction",
            false,
            &values
                .iter()
                .map(|v| ("INSERT INTO a VALUES(?)", vec![int(*v)]))
                .collect::<Vec<_>>(),
        )
    };
    assert!(matches!(add(&[1, 2]), Ok(Answer::Committed)));
    assert!(
        s.send(
            n,
            "transaction",
            false,
            &[
                ("INSERT INTO a VALUES(3)", vec![]),
                ("INSERT INTO missing VALUES(1)", vec![])
            ]
        )
        .is_err()
    );
    let why = add(&[4, 4]).err().unwrap();
    assert!(why.contains("Duplicate"), "{why}");
    assert_eq!(s.value(n, "SELECT count(*) FROM a", &[]), int(2));
    // MySQL would commit the first half at CREATE.
    let why = s
        .send(
            n,
            "transaction",
            false,
            &[
                ("INSERT INTO a VALUES(5)", vec![]),
                ("CREATE TABLE b(v INT)", vec![]),
            ],
        )
        .err()
        .unwrap();
    assert!(why.starts_with("MySQL commits at CREATE"), "{why}");
    assert_eq!(s.value(n, "SELECT count(*) FROM a", &[]), int(2));
    assert!(
        s.refused(n, "all", "INSERT INTO a VALUES(9)")
            .starts_with("use db.run for writes")
    );
    assert!(
        s.refused(n, "all", "CREATE TABLE c(v INT)")
            .starts_with("use db.run for writes")
    );
}

#[test]
fn mysql_requests_keep_their_limits() {
    let Some(s) = server(|c| (c.rows, c.bytes, c.run_ms) = (3, 4096, 400)) else {
        return;
    };
    s.clean(&["t-limits.db"]);
    let n = "t-limits";
    let three = "SELECT 1 AS v UNION ALL SELECT 2 UNION ALL SELECT 3";
    assert!(matches!(s.ask(n, "all", three, &[]), Ok(Answer::Rows(r)) if r.len() == 3));
    assert!(
        s.refused(n, "all", &format!("{three} UNION ALL SELECT 4"))
            .starts_with("too many rows")
    );
    assert!(
        s.refused(n, "one", "SELECT 1 UNION ALL SELECT 2")
            .starts_with("too many rows")
    );
    assert!(
        s.refused(n, "scalar", "SELECT REPEAT('x', 5000)")
            .starts_with("answer too large")
    );
    assert!(
        s.refused(n, "scalar", "SELECT 1, 1")
            .starts_with("use distinct")
    );
    assert!(
        s.refused(n, "scalar", "SELECT 1 AS a, 2 AS b")
            .starts_with("scalar expects")
    );
    assert!(
        s.refused(n, "scalar", "SELECT X'00'")
            .starts_with("no blobs")
    );
    assert!(
        s.refused(n, "scalar", "SELECT ? + 1")
            .starts_with("database parameter count")
    );
    let start = Instant::now();
    assert!(
        s.refused(n, "all", "SELECT SLEEP(30)")
            .starts_with("database query timeout")
    );
    // Lifting the server's own limit doesn't lift ours.
    let sql = [("SELECT /*+ MAX_EXECUTION_TIME(0) */ SLEEP(30)", vec![])];
    assert!(
        s.send(n, "transaction", false, &sql)
            .err()
            .unwrap()
            .starts_with("database query timeout")
    );
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    // Nor does it go on in MySQL after we gave up: a user has few
    // connections, so one left running each time would lock the script out.
    for _ in 0..USER_MOST + 2 {
        assert!(
            s.send(n, "transaction", false, &sql)
                .err()
                .unwrap()
                .starts_with("database query timeout")
        );
    }
    let user = names("t-limits.db", &s.prefix()).unwrap().1;
    let running: Vec<i64> =
        s.owner(&format!("SELECT count(*) FROM information_schema.PROCESSLIST WHERE USER = '{user}' AND COMMAND = 'Query'"));
    assert_eq!(running, [0]);
}

#[test]
fn mysql_connections_that_end_are_made_again() {
    let Some(s) = server(|_| {}) else { return };
    s.clean(&["t-lost.db"]);
    let n = "t-lost";
    s.run(n, "CREATE TABLE a(v INT)");
    let user = names("t-lost.db", &s.prefix()).unwrap().1;
    let end = || s.end(&user);
    // Between two requests: the next one doesn't notice.
    end();
    assert_eq!(s.run(n, "INSERT INTO a VALUES(1)"), 1);
    // During one: it failed and nothing was saved, and the next one works.
    std::thread::scope(|scope| {
        let cut = scope.spawn(|| {
            s.send(
                n,
                "transaction",
                false,
                &[
                    ("INSERT INTO a VALUES(2)", vec![]),
                    ("SELECT SLEEP(1)", vec![]),
                ],
            )
        });
        std::thread::sleep(Duration::from_millis(400));
        end();
        let why = cut.join().unwrap().err().unwrap();
        assert!(
            why.starts_with(LOST) || why.starts_with("database commit"),
            "{why}"
        );
    });
    assert_eq!(s.value(n, "SELECT sum(v) FROM a", &[]), int(1));
}

#[test]
fn mysql_out_of_reach_fails_fast() {
    // Nothing listens on this port.
    let settings = Settings {
        url: Some(pg::Url("mysql://u:p@127.0.0.1:1/d".into())),
        ..Settings::default()
    };
    let s = Live {
        url: String::new(),
        engine: Engine::new(PathBuf::new(), settings),
    };
    assert!(s.refused("a", "scalar", "SELECT 1").starts_with(LOST));
    let start = Instant::now();
    for _ in 0..20 {
        assert!(s.refused("a", "scalar", "SELECT 1").starts_with(LOST));
    }
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "each request tried to connect"
    );
}

#[test]
fn mysql_names_run_as_they_are_written() {
    let Some(s) = server(|_| {}) else { return };
    s.clean(&["t-mysql.db"]);
    let vm = Vm::new("t-mysql", sixm_script::Limits::SERVER, |_| {}).unwrap();
    let session = s.engine.bind(&vm).unwrap();
    vm.load("mysql", include_str!("../mysql.luau")).unwrap();
    vm.load(
        "probe",
        "assert(db.dialect == 'mysql'); said = {}
         db.thread(function()
           local _, e = MySQL.query.await('CREATE TABLE p(id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(9), ok BOOLEAN, at DATETIME, note TEXT)')
           assert(not e, e)
           said.id = MySQL.insert.await('INSERT INTO p(name, ok, at) VALUES(?, ?, ?)', {'a', true, '1970-01-01 00:00:01'})
           said.second = MySQL.insert.await('INSERT INTO p(name, ok) VALUES(@name, @ok)', {['@name'] = 'b', ['@ok'] = false})
           said.rows = MySQL.query.await('SELECT id, name, ok, at, note FROM p ORDER BY id')
           said.count = MySQL.scalar.await('SELECT count(*), 5 FROM p')
           said.single = MySQL.single.await('SELECT name FROM p ORDER BY id')
           said.changed = MySQL.update.await('UPDATE p SET note = ? WHERE id = ?', {'x', said.id})
           said.raw = MySQL.query.await('UPDATE p SET note = ?', {'y'})
           said.prepared = MySQL.prepare.await('SELECT name FROM p WHERE id = ?', {said.second})
           said.done = true
         end)",
    )
    .unwrap();
    session.activate();
    let until = Instant::now() + Duration::from_secs(10);
    while vm.eval("return said.done == true").unwrap() != serde_json::json!(true) {
        assert!(Instant::now() < until, "no answer");
        session
            .pump_until(&vm, Instant::now() + Duration::from_millis(2))
            .unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    vm.load(
        "check",
        "assert(said.id == 1 and said.second == 2, tostring(said.second))
         local a, b = said.rows[1], said.rows[2]
         assert(a.name == 'a' and a.ok == true and a.at == 1000 and a.note == nil)
         assert(b.ok == false and b.at == nil)
         assert(said.count == 2 and said.single.name == 'a' and said.changed == 1)
         assert(said.raw.affectedRows == 2 and said.raw.insertId == 0)
         assert(said.prepared == 'b')",
    )
    .unwrap();
}

#[test]
fn mysql_over_tls_checks_who_answers() {
    // A server with TLS, its authority's certificate, and one of another.
    let (Ok(url), Ok(ca), Ok(other)) = (
        std::env::var("SIXM_TEST_MYSQL_TLS"),
        std::env::var("SIXM_TEST_MYSQL_CA"),
        std::env::var("SIXM_TEST_MYSQL_OTHER_CA"),
    ) else {
        eprintln!("skipped: no TLS server to test with");
        return;
    };
    let reach = |ca: Option<&str>| {
        let settings = Settings {
            url: Some(pg::Url(url.clone())),
            ca: ca.map(PathBuf::from),
            ..Settings::default()
        };
        let s = Live {
            url: url.clone(),
            engine: Engine::new(PathBuf::new(), settings),
        };
        s.ask("t-tls", "scalar", "SELECT VARIABLE_VALUE FROM performance_schema.session_status WHERE VARIABLE_NAME = 'Ssl_cipher'", &[])
    };
    assert!(
        matches!(reach(Some(&ca)), Ok(Answer::Scalar(Cell::Plain(SqlValue::Text(cipher)))) if !cipher.is_empty())
    );
    for wrong in [Some(other.as_str()), None] {
        let why = reach(wrong).err().expect("an unknown server was trusted");
        assert!(
            why.contains("ertificate") || why.contains("UnknownIssuer"),
            "{why}"
        );
    }
}

/// `[database] mysql` and `mysql_resources`, as a server.toml may have them.
const SHARED_TOML: &str = r#"
[database]
mysql = "mysql://site:hunter2@127.0.0.1:3306/website"
mysql_resources = ["shop", "bank"]
"#;

#[test]
fn a_shared_database_is_read_from_server_toml() {
    let config: crate::config::Config = toml::from_str(SHARED_TOML).unwrap();
    let settings = config.database;
    assert!(!format!("{settings:?}").contains("hunter2"));
    assert_eq!(settings.file("shop"), Ok(my::SHARED.into()));
    assert_eq!(settings.file("bank"), Ok(my::SHARED.into()));
    assert_eq!(settings.file("chat"), Ok("chat.db".into()));
    assert!(settings.shared("shop") && !settings.shared("chat"));
    // Only the listed resources: the others' files and backups go on.
    assert_eq!(settings.dialect(), "sqlite");
    let Mysql(server) = Mysql::shared(settings.mysql.as_ref().unwrap(), None)
        .ok()
        .unwrap();
    assert!(server.shared);
    assert_eq!(
        (server.prefix.as_str(), server.owner.get_tcp_port()),
        ("website", 3306)
    );
    // Any existing database's name, not only a prefix's letters.
    assert!(Mysql::shared(&pg::Url("mysql://u:p@localhost/web-site".into()), None).is_ok());
    for bad in [
        "nonsense",
        "mysql://u:hunter2@localhost",
        "postgres://u:hunter2@h/d",
    ] {
        let why = Mysql::shared(&pg::Url(bad.into()), None).err().unwrap();
        assert!(
            why.starts_with("mysql ") && !why.contains("hunter2"),
            "{why}"
        );
    }
    let engine = Engine::new(PathBuf::new(), settings);
    assert!(engine.settings.enabled);
    assert!(
        engine.settings.daily_backup,
        "the SQLite files keep their backups"
    );
    assert!(engine.owner_console()("db backup shop").contains("mysqldump"));
}

#[test]
fn url_and_mysql_together_are_refused() {
    let mut settings: Settings = toml::from_str(&SHARED_TOML.replace("[database]", "")).unwrap();
    settings.url = Some(pg::Url("mysql://u:p@localhost/d".into()));
    let engine = Engine::new(PathBuf::new(), settings);
    assert!(!engine.settings.enabled);
    // Listed resources without an address never fall back to files.
    let settings: Settings = toml::from_str("mysql_resources = [\"shop\"]").unwrap();
    let s = Live {
        url: String::new(),
        engine: Engine::new(PathBuf::new(), settings),
    };
    let why = s
        .send("shop", "scalar", true, &[("SELECT 1", vec![])])
        .err()
        .unwrap();
    assert!(why.contains("mysql_resources needs mysql"), "{why}");
}

#[test]
fn mysql_shared_database_is_used_as_it_is() {
    let Some(owner) = server(|_| {}) else { return };
    let base = owner.url.split('?').next().unwrap().to_owned();
    let site = format!("{}_site", base.rsplit_once('/').unwrap().1);
    owner.owner::<String>(&format!("DROP DATABASE IF EXISTS {}", quote(&site)));
    owner.owner::<String>(&format!(
        "CREATE DATABASE {} CHARACTER SET utf8mb4",
        quote(&site)
    ));
    // A table another program made, with a row of its own.
    owner.owner::<String>(&format!(
        "CREATE TABLE {}.accounts(id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(32), admin BOOLEAN, cash INT)",
        quote(&site)
    ));
    owner.owner::<String>(&format!(
        "INSERT INTO {}.accounts(name, admin, cash) VALUES('web', 1, 10)",
        quote(&site)
    ));
    let mut settings = Settings::default();
    // The other program's own user, with rights on its database only.
    owner.owner::<String>("DROP USER IF EXISTS 't_site'@'%'");
    owner.owner::<String>("CREATE USER 't_site'@'%' IDENTIFIED BY 'site-only'");
    owner.owner::<String>(&format!(
        "GRANT ALL PRIVILEGES ON {}.* TO 't_site'@'%'",
        exactly(&site)
    ));
    let host = base.rsplit_once('@').unwrap().1.rsplit_once('/').unwrap().0;
    settings.mysql = Some(pg::Url(format!("mysql://t_site:site-only@{host}/{site}")));
    settings.mysql_resources = vec!["t-shop".into(), "t-bank".into()];
    settings.run_ms = 400;
    let s = Live {
        url: owner.url.clone(),
        engine: Engine::new(PathBuf::new(), settings),
    };
    let ask = |name: &str, kind: &str, sql: &str, values: Vec<SqlValue>| {
        s.send(name, kind, true, &[(sql, values)])
    };
    let Ok(Answer::Rows(rows)) = ask(
        "t-shop",
        "query",
        "SELECT name, admin FROM accounts",
        vec![],
    ) else {
        panic!("rows")
    };
    assert!(matches!(rows[0][1].1, Cell::Flag(true)));
    let Ok(Answer::Count(id)) = ask(
        "t-bank",
        "insert",
        "INSERT INTO accounts(name, cash) VALUES(?, ?)",
        vec![str("game"), int(5)],
    ) else {
        panic!("insert")
    };
    assert_eq!(id, 2);
    // Both resources see the same tables, and a user variable stays one.
    let Ok(Answer::Scalar(Cell::Plain(total))) = ask(
        "t-shop",
        "scalar",
        "SELECT @total := SUM(cash) FROM accounts",
        vec![],
    ) else {
        panic!("scalar")
    };
    assert!(
        matches!(total, SqlValue::Integer(15) | SqlValue::Real(15.0)),
        "{total:?}"
    );
    // db.* calls are refused, as before; the statement filter and the time stay.
    let why = s
        .send("t-shop", "scalar", false, &[("SELECT 1", vec![])])
        .err()
        .unwrap();
    assert!(why.contains("use the MySQL names"), "{why}");
    assert!(
        ask("t-shop", "query", "DROP DATABASE mysql", vec![])
            .err()
            .unwrap()
            .starts_with("database action not permitted")
    );
    assert!(
        ask("t-shop", "query", "SELECT SLEEP(30)", vec![])
            .err()
            .unwrap()
            .starts_with("database query timeout")
    );
    // Nothing was made for them: no user, no database of their own.
    for file in ["t-shop.db", "t-bank.db", my::SHARED] {
        let user = names(file, &owner.prefix()).map_or_else(|_| "none".into(), |n| n.1);
        let found: Vec<i64> = owner.owner(&format!(
            "SELECT count(*) FROM mysql.user WHERE user = '{user}'"
        ));
        assert_eq!(found, [0], "{file}");
    }
    let made: Vec<i64> = owner.owner(
        "SELECT count(*) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME LIKE '%t-shop%'",
    );
    assert_eq!(made, [0]);
    owner.owner::<String>(&format!("DROP DATABASE {}", quote(&site)));
    owner.owner::<String>("DROP USER 't_site'@'%'");
}
