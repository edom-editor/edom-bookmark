//! The WebDAV side of the sync, as floccus speaks it (WV-0055): `GET` and `PUT` of the
//! bookmark file, and a lock that is a plain file beside it.
//!
//! floccus's lock is `<file>.lock`: a sync `GET`s it; `404` means free, and the sync `PUT`s
//! it (`text/html`, `<html><body>I am a lock file</body></html>`) and `DELETE`s it when
//! done; `200` means another device is syncing, unless its `Last-Modified` is more than 15
//! minutes old (a lock left behind), which is taken over. A `PUT` of the lock answered
//! `423` or `409` is a lock too. No WebDAV `LOCK` method, no `PROPFIND`: plain files work
//! with any WebDAV server (hacdias/webdav, for one). Redirects are not followed, as
//! floccus does not by default.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use url::Url;

use edom_api::net::{Answer, Exchange, NetAccess, NetPrincipal};

/// A lock older than this is a lock left behind (floccus's `LOCK_TIMEOUT`).
pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// What floccus writes into its lock file.
pub(crate) const LOCK_BODY: &str = "<html><body>I am a lock file</body></html>";
/// Each exchange may take this long.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Why an exchange did not get what the sync wanted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DavError {
    /// Another device holds the lock.
    Locked,
    /// The server refused the user name or password (401, 403).
    Auth,
    Other(String),
}

impl std::fmt::Display for DavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DavError::Locked => f.write_str("another device is syncing (the lock file is there)"),
            DavError::Auth => f.write_str("the server refused the user name or password"),
            DavError::Other(why) => f.write_str(why),
        }
    }
}

pub(crate) struct Dav<'a> {
    net: &'a NetAccess,
    principal: NetPrincipal,
    file: Url,
    lock: Url,
    auth: Option<String>,
}

impl<'a> Dav<'a> {
    pub fn new(
        net: &'a NetAccess,
        file: &Url,
        user: Option<&str>,
        password: Option<&str>,
    ) -> Dav<'a> {
        let mut lock = file.clone();
        lock.set_path(&format!("{}.lock", file.path()));
        let auth = user.map(|user| {
            let pair = format!("{user}:{}", password.unwrap_or_default());
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair)
            )
        });
        Dav {
            net,
            principal: NetPrincipal::CoreOrigin {
                what: "bookmark sync",
                origin: file.clone(),
            },
            file: file.clone(),
            lock,
            auth,
        }
    }

    fn exchange(
        &self,
        method: &str,
        url: &Url,
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<Answer, DavError> {
        let mut headers = vec![("Cache-Control".to_owned(), "no-cache".to_owned())];
        if let Some(auth) = &self.auth {
            headers.push(("Authorization".to_owned(), auth.clone()));
        }
        let body = body.map(|(content_type, body)| {
            headers.push(("Content-Type".to_owned(), content_type.to_owned()));
            body
        });
        let answer = self
            .net
            .exchange_as(
                &Exchange {
                    method: method.to_owned(),
                    url: url.clone(),
                    headers,
                    body,
                    max_len: super::xbel::MAX_FILE_BYTES,
                    timeout: TIMEOUT,
                },
                &self.principal.clone().into(),
            )
            .map_err(|error| DavError::Other(error.message))?;
        match answer.status {
            401 | 403 => Err(DavError::Auth),
            300..=399 => Err(DavError::Other(format!(
                "{url} answered {} (a redirect, which the sync does not follow)",
                answer.status
            ))),
            _ => Ok(answer),
        }
    }

    fn failed(method: &str, url: &Url, status: u16) -> DavError {
        DavError::Other(format!("{method} {url} answered {status}"))
    }

    /// The file's bytes, `None` if there is none.
    pub fn get_file(&self) -> Result<Option<Vec<u8>>, DavError> {
        let answer = self.exchange("GET", &self.file, None)?;
        match answer.status {
            200 => Ok(Some(answer.body)),
            404 => Ok(None),
            status => Err(Dav::failed("GET", &self.file, status)),
        }
    }

    /// Write the file.
    pub fn put_file(&self, body: Vec<u8>, content_type: &str) -> Result<(), DavError> {
        let answer = self.exchange("PUT", &self.file, Some((content_type, body)))?;
        if (200..300).contains(&answer.status) {
            Ok(())
        } else {
            Err(Dav::failed("PUT", &self.file, answer.status))
        }
    }

    /// Take the lock, or say that another device holds it.
    pub fn lock(&self, now: SystemTime) -> Result<(), DavError> {
        let answer = self.exchange("GET", &self.lock, None)?;
        match answer.status {
            200 => {
                let modified = answer.header("last-modified").and_then(parse_http_date);
                match modified {
                    // Checked: a date far ahead is another device's lock, not a panic.
                    Some(at) if at.checked_add(LOCK_TIMEOUT).is_some_and(|end| end <= now) => {}
                    _ => return Err(DavError::Locked),
                }
            }
            404 => {}
            status => return Err(Dav::failed("GET", &self.lock, status)),
        }
        let answer = self.exchange(
            "PUT",
            &self.lock,
            Some(("text/html", LOCK_BODY.as_bytes().to_vec())),
        )?;
        match answer.status {
            200..=299 => Ok(()),
            423 | 409 => Err(DavError::Locked),
            status => Err(Dav::failed("PUT", &self.lock, status)),
        }
    }

    /// Give the lock back. A lock that is already gone is given back.
    pub fn unlock(&self) -> Result<(), DavError> {
        let answer = self.exchange("DELETE", &self.lock, None)?;
        match answer.status {
            200..=299 | 404 => Ok(()),
            status => Err(Dav::failed("DELETE", &self.lock, status)),
        }
    }
}

/// An HTTP date (`Tue, 17 Nov 2026 10:00:00 GMT`, RFC 9110's IMF-fixdate).
pub(crate) fn parse_http_date(text: &str) -> Option<SystemTime> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [_, day, month, year, time, zone] = parts.as_slice() else {
        return None;
    };
    if *zone != "GMT" {
        return None;
    }
    let day: i64 = day.parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| m == month)? as i64
        + 1;
    let year: i64 = year.parse().ok()?;
    let hms: Vec<i64> = time
        .split(':')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [h, m, s] = hms.as_slice() else {
        return None;
    };
    // A date only when every part is in range: no date a server sends overflows below
    // (spec/packages/bookmark.md#R68).
    if !(1970..=9999).contains(&year)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(h)
        || !(0..=59).contains(m)
        || !(0..=60).contains(s)
    {
        return None;
    }
    let days = edom_api::time::days_from_civil(year, month as u32, day as u32);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(h * 3600 + m * 60 + s)?;
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(secs).ok()?))
}

/// `at` as an HTTP date, for the tests' server.
pub fn http_date(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = edom_api::time::civil_from_days(days);

    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(m - 1) as usize];
    format!(
        "{weekday}, {d:02} {month} {y} {:02}:{:02}:{:02} GMT",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/bookmark#R22
    #[test]
    fn http_dates_read_and_write_alike() {
        let at = parse_http_date("Tue, 17 Nov 2026 10:05:09 GMT").unwrap();
        assert_eq!(http_date(at), "Tue, 17 Nov 2026 10:05:09 GMT");
        assert_eq!(
            parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"),
            Some(UNIX_EPOCH)
        );
        assert_eq!(parse_http_date("yesterday"), None);
        let now = SystemTime::now();
        let back = parse_http_date(&http_date(now)).unwrap();
        assert!(now.duration_since(back).unwrap() < Duration::from_secs(1));
    }

    // spec: packages/bookmark#R68
    #[test]
    fn a_hostile_date_is_no_date_and_never_a_panic() {
        for hostile in [
            "Sun, 04 Dec 292277026596 15:30:00 GMT",
            "Sun, 04 Dec 9223372036854775807 15:30:00 GMT",
            "Sun, 99 Dec 2026 15:30:00 GMT",
            "Sun, 04 Dec 2026 99:30:00 GMT",
            "Sun, 04 Dec 2026 15:99:00 GMT",
            "Sun, 04 Dec 2026 15:30:99 GMT",
            "Sun, 04 Dec 1969 15:30:00 GMT",
            "Sun, 04 Dec 10000 15:30:00 GMT",
            "Sun, -4 Dec 2026 15:30:00 GMT",
        ] {
            assert_eq!(parse_http_date(hostile), None, "{hostile}");
        }
        // The last year taken, and the lock's timeout added to it, are checked.
        let far = parse_http_date("Fri, 31 Dec 9999 23:59:59 GMT").unwrap();
        assert!(far.checked_add(LOCK_TIMEOUT).is_some());
    }
}
