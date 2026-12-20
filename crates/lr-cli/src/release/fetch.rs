//! The network side of `upgrade`: the only code of this program that opens an outgoing
//! connection to a download server. Everything it downloads is verified by [`super::update`]
//! before a byte of it is used.

use std::io::Read;
use std::time::Duration;

/// The repository releases are published in.
pub const REPOSITORY: &str = "alexpantiukhin/LocalRunner";

const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
const RETRIES: u32 = 5;

/// Gets a URL as bytes; tests replace it with a map.
pub trait Fetch: Send + Sync {
    /// The body at `url`, or why it could not be read.
    fn get(&self, url: &str) -> Result<Vec<u8>, String>;

    /// [`Fetch::get`] that reports the bytes read so far and the expected total (when the
    /// server says it) after every chunk; the default reports nothing.
    fn get_with(
        &self,
        url: &str,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<Vec<u8>, String> {
        let _ = progress;
        self.get(url)
    }
}

/// [`Fetch`] over HTTPS (rustls with the bundled web roots); a URL that is not `https://` is
/// refused.
pub struct UreqFetch;

impl Fetch for UreqFetch {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        self.get_with(url, &mut |_, _| {})
    }

    fn get_with(
        &self,
        url: &str,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<Vec<u8>, String> {
        if !url.starts_with("https://") {
            return Err(format!("{url}: only https downloads are allowed"));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(CONNECT_TIMEOUT)
            .timeout_read(STALL_TIMEOUT)
            .user_agent("localrunner-upgrade")
            .build();
        download_resuming(
            url,
            RETRIES,
            |from| {
                let mut request = agent.get(url);
                if from > 0 {
                    request = request.set("Range", &format!("bytes={from}-"));
                }
                let response = request.call().map_err(|e| match e {
                    ureq::Error::Status(code, response) => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_secs());
                        status_error(
                            url,
                            code,
                            |name| response.header(name).map(String::from),
                            now,
                        )
                    }
                    other => format!("{url}: {other}"),
                })?;
                let resumed = response.status() == 206;
                if resumed
                    && !response
                        .header("Content-Range")
                        .is_some_and(|v| v.trim().starts_with(&format!("bytes {from}-")))
                {
                    return Err(format!(
                        "{url}: the server answered another range than bytes={from}-"
                    ));
                }
                let length = response
                    .header("Content-Length")
                    .and_then(|v| v.trim().parse::<u64>().ok());
                Ok(Opened {
                    reader: Box::new(response.into_reader()),
                    length,
                    resumed,
                })
            },
            progress,
        )
    }
}

/// One answer of the server to a request for the body of a URL from some byte on.
pub struct Opened {
    /// The body as it comes.
    pub reader: Box<dyn Read>,
    /// How many bytes this answer carries, when the server says so.
    pub length: Option<u64>,
    /// The server honored the start byte (status 206); otherwise the body starts at byte 0.
    pub resumed: bool,
}

/// Reads a body through `open(from)`, which opens the URL from byte `from`. A body that ends
/// early or a read that fails is not the end: the download continues from the bytes already
/// held, up to `retries` times, and a server that ignores the start byte restarts it. The
/// limit on time is on silence (set by the caller on the connection), not on the whole
/// download, so a slow link that keeps delivering finishes. The final error names
/// `upgrade --offline ARCHIVE` as the way out.
pub fn download_resuming(
    url: &str,
    retries: u32,
    mut open: impl FnMut(u64) -> Result<Opened, String>,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>, String> {
    let mut body: Vec<u8> = Vec::new();
    let mut total: Option<u64> = None;
    let mut failures = 0u32;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let from = body.len() as u64;
        let attempt = open(from).and_then(|opened| {
            if from > 0 && !opened.resumed {
                body.clear();
            }
            let base = body.len() as u64;
            total = opened.length.map(|l| base + l).or(total);
            let mut reader = opened.reader.take(MAX_DOWNLOAD + 1);
            loop {
                let n = reader.read(&mut chunk).map_err(|e| format!("{url}: {e}"))?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
                progress(body.len() as u64, total);
                if body.len() as u64 > MAX_DOWNLOAD {
                    return Err(format!("{url}: larger than {} MB", MAX_DOWNLOAD >> 20));
                }
            }
            match total {
                Some(t) if (body.len() as u64) < t => Err(format!(
                    "{url}: the connection ended after {} of {t} bytes",
                    body.len()
                )),
                _ => Ok(()),
            }
        });
        match attempt {
            Ok(()) => return Ok(body),
            Err(e) if e.contains("larger than") => return Err(e),
            Err(e) => {
                failures += 1;
                if failures > retries {
                    return Err(format!(
                        "{e}; the download was retried {retries} times: fetch the release archive by hand (`gh release download`) and run `localrunner upgrade --offline ARCHIVE`"
                    ));
                }
            }
        }
    }
}

/// The error for an HTTP `code` of `url`. 403 and 429 from the GitHub API are most often its rate
/// limit of unauthenticated requests: the text says so, when it resets (from the headers
/// `x-ratelimit-reset` or `retry-after`, `now` is seconds since the epoch) and what avoids the call.
pub fn status_error(
    url: &str,
    code: u16,
    header: impl Fn(&str) -> Option<String>,
    now: u64,
) -> String {
    let plain = format!("{url}: status code {code}");
    if code != 403 && code != 429 {
        return plain;
    }
    let seconds = header("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| {
            header("x-ratelimit-reset")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|at| at.saturating_sub(now))
        });
    let resets = match seconds {
        Some(s) => format!("; it resets in about {} min", s.div_ceil(60).max(1)),
        None => String::new(),
    };
    format!(
        "{plain}: most likely the rate limit of the GitHub API for requests without a token{resets}. Name the release and skip the call: localrunner upgrade --version X.Y.Z, or take a downloaded archive: localrunner upgrade --offline ARCHIVE"
    )
}

/// The release archive for the platform this binary runs on, named as `release.yml` packs it.
pub fn asset_name() -> &'static str {
    if cfg!(windows) {
        "al-localrunner-windows-x64.zip"
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "al-localrunner-macos-arm64.tar.gz"
        } else {
            "al-localrunner-macos-x64.tar.gz"
        }
    } else if cfg!(target_arch = "aarch64") {
        "al-localrunner-linux-arm64.tar.gz"
    } else {
        "al-localrunner-linux-x64.tar.gz"
    }
}

/// Whether `version` can name a release tag: digits and dots, with an optional `-suffix` of
/// letters, digits, dots and dashes.
pub fn valid_version(version: &str) -> bool {
    let (core, suffix) = version.split_once('-').unwrap_or((version, "x"));
    let numbers: Vec<&str> = core.split('.').collect();
    numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// Where a file of release `version` lives.
pub fn asset_url(version: &str, file: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/download/v{version}/{file}")
}

/// The newest release that is neither a draft nor a pre-release, as `X.Y.Z`.
pub fn latest_version(fetch: &dyn Fetch) -> Result<String, String> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases");
    let body = fetch.get(&url)?;
    let releases: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("{url}: not JSON: {e}"))?;
    releases
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["draft"] != true && r["prerelease"] != true)
        .filter_map(|r| r["tag_name"].as_str())
        .map(|tag| tag.trim_start_matches('v'))
        .find(|v| valid_version(v))
        .map(String::from)
        .ok_or_else(|| "no release found".to_string())
}
