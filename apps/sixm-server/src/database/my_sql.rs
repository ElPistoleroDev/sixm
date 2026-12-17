//! What a script's statement may be on MySQL or MariaDB, and its parameters.
//! The `db` calls take `?`, `?3`, `:name` and `@name` as with SQLite; MySQL
//! only knows `?`, each one used once, in order. Text and quoted names are
//! left as they are; comments go.
use super::DatabaseResult;

pub(super) struct Statement {
    pub sql: String,
    /// The key of each `?`, in order. A key asked for twice is there twice.
    pub keys: Vec<String>,
    /// MySQL commits the transaction before and after it: `CREATE`, `ALTER`,
    /// `DROP`, `RENAME` and `TRUNCATE`.
    pub ends: bool,
}

/// The statements a script may send, by their first words: rows, and the
/// tables and indexes that hold them, as the SQLite authorizer allows. What
/// controls the transaction, the session, users or code (`COMMIT`, `SET`,
/// `GRANT`, `CALL`, `CREATE PROCEDURE`, `LOAD DATA`, `LOCK`) is not among them.
fn permitted(first: &str, second: &str) -> bool {
    match first {
        "SELECT" | "WITH" | "VALUES" | "TABLE" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE"
        | "TRUNCATE" => true,
        "CREATE" => matches!(
            second,
            "TABLE" | "INDEX" | "UNIQUE" | "FULLTEXT" | "SPATIAL"
        ),
        "DROP" => matches!(second, "TABLE" | "INDEX"),
        "ALTER" | "RENAME" => second == "TABLE",
        _ => false,
    }
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

/// The end of the quoted text that starts at `i` (its opening quote). `''`
/// inside is two quoted texts in a row, which MySQL joins.
fn quoted(b: &[u8], i: usize, escapes: bool) -> DatabaseResult<usize> {
    let mut at = i + 1;
    while at < b.len() {
        if escapes && b[at] == b'\\' {
            at += 2;
        } else if b[at] == b[i] {
            return Ok(at + 1);
        } else {
            at += 1;
        }
    }
    Err("unfinished quote".into())
}

/// The end of the comment that starts at `i`, if one does, and whether it
/// stays: an optimizer hint (`/*+ ... */`) is part of the statement.
fn comment(b: &[u8], i: usize) -> DatabaseResult<Option<(usize, bool)>> {
    let rest = &b[i..];
    let line = rest.starts_with(b"#")
        // `--` starts one only before a space: `5--3` is 5 minus minus 3.
        || (rest.starts_with(b"--") && rest.get(2).is_none_or(|c| c.is_ascii_whitespace() || c.is_ascii_control()));
    if line {
        return Ok(Some((
            rest.iter()
                .position(|c| *c == b'\n')
                .map_or(b.len(), |n| i + n),
            false,
        )));
    }
    if !rest.starts_with(b"/*") {
        return Ok(None);
    }
    // MySQL and MariaDB run what is in these as part of the statement.
    if rest[2..].starts_with(b"!") || rest[2..].starts_with(b"M!") {
        return Err("write the statement without version comments (/*! */)".into());
    }
    let end = rest[2..]
        .windows(2)
        .position(|w| w == b"*/")
        .ok_or("unfinished comment")?;
    Ok(Some((i + 2 + end + 2, rest[2..].starts_with(b"+"))))
}

/// `given` says which names have a value: those without one are left as
/// written (a MySQL user variable, `@total`). Without it, every name is a
/// parameter.
pub(super) fn read(sql: &str, given: Option<&dyn Fn(&str) -> bool>) -> DatabaseResult<Statement> {
    let b = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let (mut keys, mut words) = (Vec::<String>::new(), Vec::<String>::new());
    let (mut i, mut asked, mut done) = (0, 0usize, false);
    while i < b.len() {
        let run = |from: usize, of: fn(u8) -> bool| {
            from + b[from..].iter().take_while(|c| of(**c)).count()
        };
        if let Some((end, keep)) = comment(b, i)? {
            out.push_str(if keep { &sql[i..end] } else { " " });
            i = end;
            continue;
        }
        // Only space and comments after a `;` that ends the statement.
        if done && !b[i].is_ascii_whitespace() {
            return Err("one statement per call".into());
        }
        let end = match b[i] {
            b';' => {
                done = true;
                i += 1;
                continue;
            }
            b'\'' | b'"' | b'`' => {
                if words.is_empty() {
                    return Err("database action not permitted".into());
                }
                // Names in backticks take no backslash escapes.
                quoted(b, i, b[i] != b'`')?
            }
            c if word(c) => {
                let end = run(i, word);
                if words.len() < 2 {
                    words.push(sql[i..end].to_ascii_uppercase());
                }
                end
            }
            // A system variable, `@@sql_mode` or `@@session.time_zone`.
            b'@' if b.get(i + 1) == Some(&b'@') => run(i + 2, |c| word(c) || c == b'.'),
            b'?' | b':' | b'@' => {
                let numbered = b[i] == b'?';
                let end = if numbered {
                    run(i + 1, |c| c.is_ascii_digit())
                } else {
                    run(i + 1, word)
                };
                let name = &sql[i + 1..end];
                let key = if numbered {
                    asked = if name.is_empty() {
                        asked + 1
                    } else {
                        name.parse().map_err(|_| "bad parameter number")?
                    };
                    if asked == 0 {
                        return Err("parameters are ?1 and up".into());
                    }
                    Some(asked.to_string())
                } else {
                    // Not `:=`, and not a name that starts with a digit.
                    let named = name
                        .bytes()
                        .next()
                        .is_some_and(|c| !c.is_ascii_digit() && c != b'$');
                    if named && given.is_some_and(|given| !given(name)) {
                        // Copied whole, so that the name isn't read as a word.
                        out.push_str(&sql[i..end]);
                        i = end;
                        continue;
                    }
                    named.then(|| name.to_owned())
                };
                if let Some(key) = key {
                    keys.push(key);
                    out.push('?');
                    i = end;
                    continue;
                }
                i + 1
            }
            c => {
                // A statement starts with a word; `(SELECT ...)` is one too.
                if words.is_empty() && !(c == b'(' || c.is_ascii_whitespace()) {
                    return Err("database action not permitted".into());
                }
                i + 1
            }
        };
        out.push_str(&sql[i..end]);
        i = end;
    }
    let at = |n: usize| words.get(n).map_or("", String::as_str);
    if !permitted(at(0), at(1)) {
        return Err("database action not permitted".into());
    }
    let ends = matches!(at(0), "CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE");
    Ok(Statement {
        sql: out.trim_end().to_owned(),
        keys,
        ends,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_become_question_marks_in_order() {
        for (sql, want, keys) in [
            ("SELECT ?, ?", "SELECT ?, ?", "1,2"),
            ("SELECT ?2, ?1, ?2", "SELECT ?, ?, ?", "2,1,2"),
            ("SELECT :a, @b, :a", "SELECT ?, ?, ?", "a,b,a"),
            (
                "SELECT '?', \"a?\", `b?`, ? -- ?\n, ?",
                "SELECT '?', \"a?\", `b?`, ?  \n, ?",
                "1,2",
            ),
            ("SELECT 'it''s ?', ?", "SELECT 'it''s ?', ?", "1"),
            (r"SELECT 'it\'s ?', ?", r"SELECT 'it\'s ?', ?", "1"),
            (r#"SELECT "a\"?", ?"#, r#"SELECT "a\"?", ?"#, "1"),
            ("SELECT `a``?`, ?", "SELECT `a``?`, ?", "1"),
            ("SELECT /* ? */ ? # ?", "SELECT   ?", "1"),
            ("SELECT 5--3, ?", "SELECT 5--3, ?", "1"),
            (
                "SELECT /*+ MAX_EXECUTION_TIME(9) */ ?",
                "SELECT /*+ MAX_EXECUTION_TIME(9) */ ?",
                "1",
            ),
            (
                "SELECT @@sql_mode, @@session.time_zone, ?",
                "SELECT @@sql_mode, @@session.time_zone, ?",
                "1",
            ),
            ("SELECT @n := ?", "SELECT ? := ?", "n,1"),
            (
                "SELECT * FROM t LIMIT ?, ?",
                "SELECT * FROM t LIMIT ?, ?",
                "1,2",
            ),
            (
                "INSERT INTO t(a) VALUES(?) ON DUPLICATE KEY UPDATE a = VALUES(a);",
                "INSERT INTO t(a) VALUES(?) ON DUPLICATE KEY UPDATE a = VALUES(a)",
                "1",
            ),
            ("SELECT 1 ;  -- done", "SELECT 1", ""),
            ("SELECT 'é', :é", "SELECT 'é', ?", "é"),
            (
                "SELECT a$b FROM t WHERE c = ?",
                "SELECT a$b FROM t WHERE c = ?",
                "1",
            ),
        ] {
            let got = read(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert_eq!(
                (got.sql.as_str(), got.keys.join(",").as_str()),
                (want, keys),
                "{sql}"
            );
        }
        for bad in [
            "SELECT 'x",
            "SELECT \"x",
            "SELECT `x",
            "SELECT /* x",
            "SELECT ?0",
            "SELECT ?99999999999999999999999",
            r"SELECT 'x\",
            "SELECT 1; SELECT 2",
            "SELECT 1; DROP TABLE t",
            "SELECT /*!50000 1 */",
            "SELECT /*M!100000 1 */",
        ] {
            assert!(read(bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn mysql_names_leave_user_variables_without_a_value() {
        let given = |key: &str| matches!(key, "id" | "1");
        let got = read(
            "SELECT @total := SUM(cash), @id, :id, ?, @@version FROM t WHERE a = @a",
            Some(&given),
        )
        .unwrap();
        assert_eq!(
            got.sql,
            "SELECT @total := SUM(cash), ?, ?, ?, @@version FROM t WHERE a = @a"
        );
        assert_eq!(got.keys, ["id", "id", "1"]);
    }

    #[test]
    fn only_rows_tables_and_indexes() {
        for sql in [
            "select 1",
            "-- note\n SELECT 1",
            "# note\nSELECT 1",
            "/* a */ SELECT 1",
            "(SELECT 1)",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "VALUES ROW(1)",
            "TABLE t",
            "insert into a values(1)",
            "REPLACE INTO a VALUES(1)",
            "UPDATE a SET b = 1 LIMIT 1",
            "DELETE FROM a",
            "CREATE TABLE a(id INT AUTO_INCREMENT PRIMARY KEY) DEFAULT CHARSET=utf8mb4",
            "create unique index a on b(c)",
            "CREATE INDEX a ON b(c)",
            "CREATE FULLTEXT INDEX a ON b(c)",
            "DROP TABLE a",
            "DROP INDEX a ON b",
            "ALTER TABLE a ADD b INT",
            "RENAME TABLE a TO b",
            "TRUNCATE a",
            "TRUNCATE TABLE a",
        ] {
            assert!(read(sql, None).is_ok(), "{sql}");
        }
        for sql in [
            "",
            "  ",
            ";",
            "COMMIT",
            "rollback",
            "BEGIN",
            "START TRANSACTION",
            "/* SELECT */ COMMIT",
            "-- SELECT\nCOMMIT",
            "#SELECT\nCOMMIT",
            "SAVEPOINT a",
            "SET autocommit = 1",
            "SET SESSION max_execution_time = 0",
            "SET STATEMENT max_statement_time = 0 FOR SELECT 1",
            "SET ROLE x",
            "USE other",
            "DO SLEEP(9)",
            "CALL p()",
            "CREATE PROCEDURE p() SELECT 1",
            "CREATE FUNCTION f() RETURNS INT RETURN 1",
            "CREATE TRIGGER t",
            "CREATE EVENT e",
            "CREATE VIEW v AS SELECT 1",
            "CREATE USER x",
            "CREATE DATABASE x",
            "CREATE TEMPORARY TABLE a(b INT)",
            "CREATE OR REPLACE TABLE a(b INT)",
            "GRANT SELECT ON a TO b",
            "REVOKE ALL ON a FROM b",
            "DROP DATABASE x",
            "DROP USER x",
            "ALTER USER x",
            "ALTER DATABASE x",
            "LOCK TABLES a WRITE",
            "UNLOCK TABLES",
            "LOAD DATA LOCAL INFILE 'x' INTO TABLE a",
            "HANDLER a OPEN",
            "KILL 1",
            "SHOW GRANTS",
            "FLUSH PRIVILEGES",
            "PREPARE s FROM 'SELECT 1'",
            "EXECUTE s",
            "XA START 'x'",
            "INSTALL PLUGIN x SONAME 'y'",
            "EXPLAIN ANALYZE DELETE FROM a",
            "'SELECT' COMMIT",
            "`SELECT` COMMIT",
            "; SELECT 1",
            "/*!COMMIT*/ SELECT 1",
        ] {
            assert!(read(sql, None).is_err(), "{sql}");
        }
    }

    #[test]
    fn statements_that_end_a_transaction_are_known() {
        for (sql, ends) in [
            ("CREATE TABLE a(b INT)", true),
            ("alter table a add c int", true),
            ("DROP INDEX a ON b", true),
            ("TRUNCATE a", true),
            ("RENAME TABLE a TO b", true),
            ("INSERT INTO a VALUES(1)", false),
            ("SELECT 1", false),
        ] {
            assert_eq!(read(sql, None).unwrap().ends, ends, "{sql}");
        }
    }
}
