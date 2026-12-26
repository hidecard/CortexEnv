//! Redis distributed queue (Phase 30, TODO 389).
//!
//! Optional replacement for the Phase 29 claim-file coordination:
//! when `CORTEXENV_REDIS_URL` is set, async job ids are pushed to a
//! Redis list and workers claim them with an atomic `BLMOVE` into a
//! processing list plus a `SET NX PX` claim key with a lease. The
//! atomic move gives the same exactly-one-winner semantics as the
//! claim files, without a shared filesystem for coordination.
//!
//! Job records and artifacts still live in the shared data
//! directory (the durable store); Redis carries queue/claim state
//! only. A processing entry whose claim lease expired (worker died
//! mid-job) is returned to the queue by [`RedisQueue::reap_stale`];
//! the claiming worker re-checks the record state, so re-queueing a
//! job that already reached a terminal state is harmless.
//!
//! The client is a small std-only RESP implementation (no new
//! dependency): `redis://[:password@]host[:port][/db]`, plain TCP,
//! no TLS/cluster/sentinel. Put Redis on a private network or
//! behind a TLS proxy; the password travels in cleartext otherwise.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    time::Duration,
};
use uuid::Uuid;

/// Default key prefix for queue/processing/claim keys.
pub const DEFAULT_PREFIX: &str = "cortexenv";

/// `CORTEXENV_REDIS_URL` when set and non-empty.
pub fn redis_url_from_env() -> Option<String> {
    std::env::var("CORTEXENV_REDIS_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Parsed `redis://` connection settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisConfig {
    /// Hostname or IP.
    pub host: String,
    /// TCP port (default 6379).
    pub port: u16,
    /// Logical database index (default 0).
    pub db: u32,
    /// AUTH password, when present in the URL.
    pub password: Option<String>,
}

/// Parse `redis://[:password@]host[:port][/db]`.
pub fn parse_redis_url(url: &str) -> Result<RedisConfig, String> {
    let rest = url
        .strip_prefix("redis://")
        .ok_or_else(|| format!("redis url must start with redis:// : {url}"))?;
    let (authority, db_part) = match rest.split_once('/') {
        Some((authority, db)) => (authority, Some(db)),
        None => (rest, None),
    };
    let (password, host_port) = match authority.rsplit_once('@') {
        Some((userinfo, host_port)) => {
            let password = userinfo.strip_prefix(':').unwrap_or(userinfo).to_string();
            (
                if password.is_empty() {
                    None
                } else {
                    Some(password)
                },
                host_port,
            )
        }
        None => (None, authority),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => (
            host.to_string(),
            port.parse::<u16>()
                .map_err(|_| format!("invalid redis port in url: {url}"))?,
        ),
        _ => (host_port.to_string(), 6379),
    };
    if host.is_empty() {
        return Err(format!("redis url has no host: {url}"));
    }
    let db = match db_part {
        Some(db) if !db.is_empty() => db
            .parse::<u32>()
            .map_err(|_| format!("invalid redis db in url: {url}"))?,
        _ => 0,
    };
    Ok(RedisConfig {
        host,
        port,
        db,
        password,
    })
}

/// One RESP reply value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RespValue {
    /// `+OK`
    Simple(String),
    /// `-ERR ...`
    Error(String),
    /// `:123`
    Integer(i64),
    /// `$3\r\nfoo`, `$-1` is `None`.
    Bulk(Option<Vec<u8>>),
    /// `*2 ...`, `*-1` is `None`.
    Array(Option<Vec<RespValue>>),
}

impl RespValue {
    /// Bulk/simple payload as text, when present.
    pub fn as_text(&self) -> Option<String> {
        match self {
            RespValue::Simple(text) => Some(text.clone()),
            RespValue::Bulk(Some(bytes)) => String::from_utf8(bytes.clone()).ok(),
            _ => None,
        }
    }

    /// Integer payload, when present.
    pub fn as_integer(&self) -> Option<i64> {
        match self {
            RespValue::Integer(value) => Some(*value),
            _ => None,
        }
    }
}

/// Encode one command as a RESP array of bulk strings.
pub fn encode_command(args: &[&str]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        out.extend_from_slice(arg.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Read one RESP value.
pub fn read_resp(reader: &mut impl BufRead) -> std::io::Result<RespValue> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "redis connection closed",
        ));
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let (kind, rest) = line.split_at(1.min(line.len()));
    match kind {
        "+" => Ok(RespValue::Simple(rest.to_string())),
        "-" => Ok(RespValue::Error(rest.to_string())),
        ":" => rest
            .parse::<i64>()
            .map(RespValue::Integer)
            .map_err(|_| invalid("integer")),
        "$" => {
            let len: i64 = rest.parse().map_err(|_| invalid("bulk length"))?;
            if len < 0 {
                return Ok(RespValue::Bulk(None));
            }
            let mut buf = vec![0u8; len as usize + 2];
            reader.read_exact(&mut buf)?;
            buf.truncate(len as usize);
            Ok(RespValue::Bulk(Some(buf)))
        }
        "*" => {
            let len: i64 = rest.parse().map_err(|_| invalid("array length"))?;
            if len < 0 {
                return Ok(RespValue::Array(None));
            }
            let mut items = Vec::with_capacity(len as usize);
            for _ in 0..len {
                items.push(read_resp(reader)?);
            }
            Ok(RespValue::Array(Some(items)))
        }
        _ => Err(invalid("reply type")),
    }
}

fn invalid(what: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("invalid redis {what}"),
    )
}

/// Blocking RESP client with bounded timeouts.
pub struct RedisClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl RedisClient {
    /// Connect, AUTH (when a password is configured), SELECT db.
    pub fn connect(config: &RedisConfig) -> Result<Self, String> {
        let addr = (config.host.as_str(), config.port)
            .to_socket_addrs()
            .map_err(|error| format!("redis resolve {}: {error}", config.host))?
            .next()
            .ok_or_else(|| format!("redis resolve {}: no address", config.host))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|error| format!("redis connect {addr}: {error}"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|error| format!("redis socket: {error}"))?;
        let writer = stream
            .try_clone()
            .map_err(|error| format!("redis socket: {error}"))?;
        let mut client = Self {
            reader: BufReader::new(stream),
            writer,
        };
        if let Some(password) = &config.password {
            client.command(&["AUTH", password])?;
        }
        if config.db != 0 {
            client.command(&["SELECT", &config.db.to_string()])?;
        }
        Ok(client)
    }

    /// Run one command; a Redis error reply is an `Err`.
    pub fn command(&mut self, args: &[&str]) -> Result<RespValue, String> {
        self.writer
            .write_all(&encode_command(args))
            .map_err(|error| format!("redis write: {error}"))?;
        match read_resp(&mut self.reader) {
            Ok(RespValue::Error(message)) => Err(format!("redis error: {message}")),
            Ok(value) => Ok(value),
            Err(error) => Err(format!("redis read: {error}")),
        }
    }
}

/// Queue/claim operations over one Redis connection. Not internally
/// synchronized — wrap in a `Mutex` to share, or open one per worker.
pub struct RedisQueue {
    client: RedisClient,
    prefix: String,
}

impl RedisQueue {
    /// Connect from a `redis://` URL with the default key prefix.
    pub fn connect(url: &str) -> Result<Self, String> {
        Self::connect_with_prefix(url, DEFAULT_PREFIX)
    }

    /// Connect from a `redis://` URL with a custom key prefix
    /// (several deployments can share one Redis).
    pub fn connect_with_prefix(url: &str, prefix: &str) -> Result<Self, String> {
        let config = parse_redis_url(url)?;
        Ok(Self {
            client: RedisClient::connect(&config)?,
            prefix: prefix.trim_end_matches(':').to_string(),
        })
    }

    fn queue_key(&self) -> String {
        format!("{}:queue", self.prefix)
    }

    fn processing_key(&self) -> String {
        format!("{}:processing", self.prefix)
    }

    fn claim_key(&self, job_id: &Uuid) -> String {
        format!("{}:claim:{job_id}", self.prefix)
    }

    /// Liveness check.
    pub fn ping(&mut self) -> Result<(), String> {
        self.client.command(&["PING"]).map(|_| ())
    }

    /// Push a job id onto the queue (FIFO: RPUSH + claim from left).
    pub fn enqueue(&mut self, job_id: &Uuid) -> Result<(), String> {
        let queue = self.queue_key();
        self.client
            .command(&["RPUSH", &queue, &job_id.to_string()])
            .map(|_| ())
    }

    /// Queued (not yet claimed) job count.
    pub fn depth(&mut self) -> Result<usize, String> {
        let queue = self.queue_key();
        Ok(self
            .client
            .command(&["LLEN", &queue])?
            .as_integer()
            .unwrap_or(0)
            .max(0) as usize)
    }

    /// Atomically move the oldest queued job to the processing list
    /// and take its claim lease. `wait` bounds the blocking move
    /// (zero = non-blocking). Exactly one worker wins each job.
    /// Returns `None` when the queue is empty or the moved job
    /// already carries a live claim (duplicate enqueue; the owner
    /// or the reaper settles it).
    pub fn claim_next(
        &mut self,
        worker_id: &str,
        lease: Duration,
        wait: Duration,
    ) -> Result<Option<Uuid>, String> {
        let queue = self.queue_key();
        let processing = self.processing_key();
        let moved = if wait.is_zero() {
            self.client
                .command(&["LMOVE", &queue, &processing, "LEFT", "RIGHT"])?
        } else {
            // BLMOVE timeout is whole seconds in RESP2 servers.
            let secs = wait.as_secs().max(1).to_string();
            self.client
                .command(&["BLMOVE", &queue, &processing, "LEFT", "RIGHT", &secs])?
        };
        let Some(text) = moved.as_text() else {
            return Ok(None);
        };
        let job_id = Uuid::parse_str(&text)
            .map_err(|_| format!("redis queue holds a non-uuid entry: {text}"))?;
        let claim = self.claim_key(&job_id);
        let lease_ms = lease.as_millis().max(1).to_string();
        let taken = self
            .client
            .command(&["SET", &claim, worker_id, "NX", "PX", &lease_ms])?;
        if taken.as_text().as_deref() != Some("OK") {
            // Duplicate enqueue of a job another worker owns: drop
            // our processing copy, the owner settles the original.
            let _ = self
                .client
                .command(&["LREM", &processing, "1", &job_id.to_string()]);
            return Ok(None);
        }
        Ok(Some(job_id))
    }

    /// Job reached a terminal state: drop the processing entry and
    /// release the claim when still owned by `worker_id`.
    pub fn complete(&mut self, job_id: &Uuid, worker_id: &str) -> Result<(), String> {
        let processing = self.processing_key();
        self.client
            .command(&["LREM", &processing, "1", &job_id.to_string()])?;
        self.release_claim(job_id, worker_id)
    }

    /// Transient failure: return the job to the queue for another
    /// attempt and release the claim.
    pub fn requeue(&mut self, job_id: &Uuid, worker_id: &str) -> Result<(), String> {
        let processing = self.processing_key();
        self.client
            .command(&["LREM", &processing, "1", &job_id.to_string()])?;
        self.enqueue(job_id)?;
        self.release_claim(job_id, worker_id)
    }

    fn release_claim(&mut self, job_id: &Uuid, worker_id: &str) -> Result<(), String> {
        // Owner-checked delete (compare-and-delete Lua): a worker
        // whose lease expired must not delete the new owner's claim.
        let claim = self.claim_key(job_id);
        self.client.command(&[
            "EVAL",
            "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) else return 0 end",
            "1",
            &claim,
            worker_id,
        ])?;
        Ok(())
    }

    /// Return processing entries whose claim lease expired to the
    /// queue (claiming worker died). Returns how many were moved.
    pub fn reap_stale(&mut self) -> Result<usize, String> {
        let processing = self.processing_key();
        let entries = self.client.command(&["LRANGE", &processing, "0", "-1"])?;
        let RespValue::Array(Some(items)) = entries else {
            return Ok(0);
        };
        let mut moved = 0;
        for item in items {
            let Some(text) = item.as_text() else { continue };
            let Ok(job_id) = Uuid::parse_str(&text) else {
                continue;
            };
            let claim = self.claim_key(&job_id);
            let owner = self.client.command(&["GET", &claim])?;
            if owner.as_text().is_none() {
                self.client.command(&["LREM", &processing, "1", &text])?;
                self.enqueue(&job_id)?;
                moved += 1;
            }
        }
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::{HashMap, VecDeque},
        net::TcpListener,
        sync::{Arc, Mutex},
        time::Instant,
    };

    #[test]
    fn redis_url_parsing() {
        let plain = parse_redis_url("redis://127.0.0.1").unwrap();
        assert_eq!(plain.host, "127.0.0.1");
        assert_eq!(plain.port, 6379);
        assert_eq!(plain.db, 0);
        assert_eq!(plain.password, None);
        let full = parse_redis_url("redis://:secret@redis.internal:6380/2").unwrap();
        assert_eq!(full.host, "redis.internal");
        assert_eq!(full.port, 6380);
        assert_eq!(full.db, 2);
        assert_eq!(full.password.as_deref(), Some("secret"));
        assert!(parse_redis_url("http://127.0.0.1").is_err());
        assert!(parse_redis_url("redis://").is_err());
        assert!(parse_redis_url("redis://host:notaport").is_err());
        assert!(parse_redis_url("redis://host/xyz").is_err());
    }

    #[test]
    fn resp_encode_decode_roundtrip() {
        let wire = encode_command(&["RPUSH", "cortexenv:queue", "abc"]);
        let mut reader = BufReader::new(&wire[..]);
        let value = read_resp(&mut reader).unwrap();
        assert_eq!(
            value,
            RespValue::Array(Some(vec![
                RespValue::Bulk(Some(b"RPUSH".to_vec())),
                RespValue::Bulk(Some(b"cortexenv:queue".to_vec())),
                RespValue::Bulk(Some(b"abc".to_vec())),
            ]))
        );
        for (wire, expected) in [
            ("+OK\r\n", RespValue::Simple("OK".into())),
            (":42\r\n", RespValue::Integer(42)),
            ("$-1\r\n", RespValue::Bulk(None)),
            ("*-1\r\n", RespValue::Array(None)),
            ("-ERR nope\r\n", RespValue::Error("ERR nope".into())),
        ] {
            let mut reader = BufReader::new(wire.as_bytes());
            assert_eq!(read_resp(&mut reader).unwrap(), expected);
        }
    }

    // -- in-process fake Redis (RESP) for queue semantics ----------
    // This VM has no redis-server; the fake implements exactly the
    // commands RedisQueue issues, with real list/string/expiry
    // state shared across connections. Real-Redis execution stays
    // unverified and is documented as such.

    #[derive(Default)]
    struct FakeState {
        lists: HashMap<String, VecDeque<String>>,
        strings: HashMap<String, (String, Option<Instant>)>,
    }

    impl FakeState {
        fn get_live(&mut self, key: &str) -> Option<String> {
            match self.strings.get(key) {
                Some((value, Some(expiry))) if *expiry <= Instant::now() => {
                    self.strings.remove(key);
                    None
                }
                Some((value, _)) => Some(value.clone()),
                None => None,
            }
        }
    }

    fn bulk(text: Option<&str>) -> Vec<u8> {
        match text {
            Some(text) => format!("${}\r\n{text}\r\n", text.len()).into_bytes(),
            None => b"$-1\r\n".to_vec(),
        }
    }

    fn fake_command(state: &mut FakeState, args: &[String]) -> Vec<u8> {
        let cmd = args
            .first()
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_default();
        match cmd.as_str() {
            "PING" => b"+PONG\r\n".to_vec(),
            "AUTH" | "SELECT" => b"+OK\r\n".to_vec(),
            "RPUSH" => {
                let list = state.lists.entry(args[1].clone()).or_default();
                list.push_back(args[2].clone());
                format!(":{}\r\n", list.len()).into_bytes()
            }
            "LLEN" => {
                let len = state.lists.get(&args[1]).map(|l| l.len()).unwrap_or(0);
                format!(":{len}\r\n").into_bytes()
            }
            "LMOVE" | "BLMOVE" => {
                // Non-blocking semantics: empty source is a nil bulk
                // (real BLMOVE would wait; tests enqueue first).
                let value = state
                    .lists
                    .get_mut(&args[1])
                    .and_then(|list| list.pop_front());
                match value {
                    Some(value) => {
                        state
                            .lists
                            .entry(args[2].clone())
                            .or_default()
                            .push_back(value.clone());
                        bulk(Some(&value))
                    }
                    None => bulk(None),
                }
            }
            "LREM" => {
                let mut removed = 0;
                if let Some(list) = state.lists.get_mut(&args[1]) {
                    if let Some(pos) = list.iter().position(|item| item == &args[3]) {
                        list.remove(pos);
                        removed = 1;
                    }
                }
                format!(":{removed}\r\n").into_bytes()
            }
            "LRANGE" => {
                let items: Vec<String> = state
                    .lists
                    .get(&args[1])
                    .map(|list| list.iter().cloned().collect())
                    .unwrap_or_default();
                let mut out = format!("*{}\r\n", items.len()).into_bytes();
                for item in &items {
                    out.extend_from_slice(&bulk(Some(item)));
                }
                out
            }
            "SET" => {
                // SET key value NX PX ms (the only form issued).
                if state.get_live(&args[1]).is_some() {
                    return bulk(None);
                }
                let expiry = args
                    .iter()
                    .position(|arg| arg.eq_ignore_ascii_case("PX"))
                    .and_then(|i| args.get(i + 1))
                    .and_then(|ms| ms.parse::<u64>().ok())
                    .map(|ms| Instant::now() + Duration::from_millis(ms));
                state
                    .strings
                    .insert(args[1].clone(), (args[2].clone(), expiry));
                b"+OK\r\n".to_vec()
            }
            "GET" => {
                let value = state.get_live(&args[1]);
                bulk(value.as_deref())
            }
            "DEL" => {
                let removed = state.strings.remove(&args[1]).is_some();
                format!(":{}\r\n", removed as i64).into_bytes()
            }
            "EVAL" => {
                // Owner-checked claim delete: EVAL script 1 key worker.
                let key = &args[3];
                let worker = &args[4];
                if state.get_live(key).as_deref() == Some(worker.as_str()) {
                    state.strings.remove(key);
                    b":1\r\n".to_vec()
                } else {
                    b":0\r\n".to_vec()
                }
            }
            _ => format!("-ERR unknown command {cmd}\r\n").into_bytes(),
        }
    }

    fn spawn_fake_redis() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(FakeState::default()));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let state = Arc::clone(&state);
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut writer = stream;
                    loop {
                        let Ok(RespValue::Array(Some(items))) = read_resp(&mut reader) else {
                            break;
                        };
                        let args: Vec<String> =
                            items.iter().filter_map(|item| item.as_text()).collect();
                        let reply = fake_command(&mut state.lock().unwrap(), &args);
                        if writer.write_all(&reply).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        format!("redis://{addr}")
    }

    #[test]
    fn redis_queue_claim_is_exactly_once_and_requeues() {
        let url = spawn_fake_redis();
        let mut api = RedisQueue::connect(&url).unwrap();
        let mut worker_a = RedisQueue::connect(&url).unwrap();
        let mut worker_b = RedisQueue::connect(&url).unwrap();
        api.ping().unwrap();
        let job = Uuid::new_v4();
        api.enqueue(&job).unwrap();
        assert_eq!(api.depth().unwrap(), 1);
        // Exactly one worker wins the single queued job.
        let lease = Duration::from_secs(30);
        assert_eq!(
            worker_a
                .claim_next("worker-a", lease, Duration::ZERO)
                .unwrap(),
            Some(job)
        );
        assert_eq!(
            worker_b
                .claim_next("worker-b", lease, Duration::ZERO)
                .unwrap(),
            None
        );
        assert_eq!(api.depth().unwrap(), 0);
        // Transient failure requeues; the other worker can take it.
        worker_a.requeue(&job, "worker-a").unwrap();
        assert_eq!(api.depth().unwrap(), 1);
        assert_eq!(
            worker_b
                .claim_next("worker-b", lease, Duration::ZERO)
                .unwrap(),
            Some(job)
        );
        // A non-owner complete must not delete worker-b's claim:
        // reaping finds the live claim and moves nothing.
        worker_a.complete(&job, "worker-a").unwrap();
        assert_eq!(api.reap_stale().unwrap(), 0);
        worker_b.complete(&job, "worker-b").unwrap();
        assert_eq!(api.depth().unwrap(), 0);
        assert_eq!(api.reap_stale().unwrap(), 0);
    }

    #[test]
    fn redis_queue_reaps_expired_claims() {
        let url = spawn_fake_redis();
        let mut api = RedisQueue::connect(&url).unwrap();
        let mut worker = RedisQueue::connect(&url).unwrap();
        let job = Uuid::new_v4();
        api.enqueue(&job).unwrap();
        // 30 ms lease, then the "worker dies" (never completes).
        assert_eq!(
            worker
                .claim_next("worker-a", Duration::from_millis(30), Duration::ZERO)
                .unwrap(),
            Some(job)
        );
        assert_eq!(api.reap_stale().unwrap(), 0, "live claim is not reaped");
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(api.reap_stale().unwrap(), 1, "expired claim re-queued");
        assert_eq!(api.depth().unwrap(), 1);
        assert_eq!(
            worker
                .claim_next("worker-b", Duration::from_secs(30), Duration::ZERO)
                .unwrap(),
            Some(job)
        );
    }
}
