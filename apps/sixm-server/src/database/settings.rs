#[derive(Clone, Debug, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    daily_backup: bool,
    /// A PostgreSQL, MySQL or MariaDB server to use instead of SQLite files,
    /// and the file of the authority that signed its certificate when it is
    /// not a public one.
    url: Option<pg::Url>,
    ca: Option<PathBuf>,
    rows: usize,
    bytes: usize,
    sql: usize,
    values: usize,
    statements: usize,
    run_ms: u64,
    wait_ms: u64,
    open: usize,
    file_bytes: u64,
    groups: BTreeMap<String, Vec<String>>,
    /// One MySQL or MariaDB database that exists already, shared with other
    /// programs, for the resources in `mysql_resources` only. Not with `url`.
    mysql: Option<pg::Url>,
    mysql_resources: Vec<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_backup: true,
            url: None,
            ca: None,
            rows: 1000,
            bytes: 1 << 20,
            sql: 16384,
            values: 250,
            statements: 64,
            run_ms: 2000,
            wait_ms: 5000,
            open: 64,
            file_bytes: 1 << 30,
            groups: Default::default(),
            mysql: None,
            mysql_resources: Vec::new(),
        }
    }
}
fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
        && !matches!(s, "con" | "aux" | "prn" | "nul")
        && !(s.len() == 4
            && (s.starts_with("com") || s.starts_with("lpt"))
            && s.as_bytes()[3].is_ascii_digit())
}
impl Settings {
    /// What `db.dialect` tells scripts: the SQL that `url` takes.
    fn dialect(&self) -> &'static str {
        match &self.url {
            None => "sqlite",
            Some(url) if my::takes(&url.0) => "mysql",
            Some(_) => "postgres",
        }
    }
    /// Whether the resource is on the shared MySQL database (`mysql`).
    fn shared(&self, name: &str) -> bool {
        self.mysql_resources.iter().any(|r| r == name)
    }
    fn file(&self, name: &str) -> DatabaseResult<String> {
        if !self.enabled {
            return Err("database disabled".into());
        }
        if !name_ok(name) {
            return Err("use a lowercase resource name for the database".into());
        }
        if self.shared(name) {
            return Ok(my::SHARED.into());
        }
        let mut file = None;
        for (g, members) in &self.groups {
            if !name_ok(g) {
                return Err("bad database group".into());
            }
            if members.iter().any(|s| s == name) && file.replace(g).is_some() {
                return Err("multiple database groups".into());
            }
        }
        // Group names cannot collide with existing private files.
        Ok(file.map_or_else(|| format!("{name}.db"), |g| format!("group.{g}.db")))
    }
}
