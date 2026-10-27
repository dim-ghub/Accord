//! Matrix links: `https://matrix.to/#/…` and `matrix:` URIs (MSC2312), plus bare identifiers.

/// What a link points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatrixLink {
    /// A room by ID or alias, with servers to join through.
    Room { room: String, via: Vec<String> },
    /// A message in a room.
    Event { room: String, event: String, via: Vec<String> },
    /// A user.
    User(String),
}

impl MatrixLink {
    /// The room (ID or alias) the link is in, if any.
    pub fn room(&self) -> Option<&str> {
        match self {
            Self::Room { room, .. } | Self::Event { room, .. } => Some(room),
            Self::User(_) => None,
        }
    }

    pub fn via(&self) -> &[String] {
        match self {
            Self::Room { via, .. } | Self::Event { via, .. } => via,
            Self::User(_) => &[],
        }
    }
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn via_of(query: Option<&str>) -> Vec<String> {
    query
        .unwrap_or_default()
        .split('&')
        .filter_map(|kv| kv.strip_prefix("via="))
        .map(decode)
        .filter(|v| !v.is_empty())
        .collect()
}

fn from_ids(first: &str, second: Option<&str>, via: Vec<String>) -> Option<MatrixLink> {
    let first = decode(first);
    match first.chars().next()? {
        '@' => Some(MatrixLink::User(first)),
        '!' | '#' => match second.map(decode).filter(|e| e.starts_with('$')) {
            Some(event) => Some(MatrixLink::Event { room: first, event, via }),
            None => Some(MatrixLink::Room { room: first, via }),
        },
        _ => None,
    }
}

/// Parse a matrix.to link, a `matrix:` URI or a bare `#alias:server` / `!id:server` / `@user:server`.
pub fn parse_matrix_link(input: &str) -> Option<MatrixLink> {
    let s = input.trim();
    if let Some(rest) = s.strip_prefix("https://matrix.to/#/").or_else(|| s.strip_prefix("http://matrix.to/#/")) {
        let (path, query) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        let mut parts = path.splitn(2, '/');
        let first = parts.next()?;
        return from_ids(first, parts.next(), via_of(query));
    }
    if let Some(rest) = s.strip_prefix("matrix:") {
        let (path, query) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        let segs: Vec<&str> = path.split('/').collect();
        let via = via_of(query);
        let id = |sigil: char, v: &str| format!("{sigil}{}", decode(v));
        return match segs.as_slice() {
            ["u", user, ..] => Some(MatrixLink::User(id('@', user))),
            ["r", alias, "e", event, ..] => {
                Some(MatrixLink::Event { room: id('#', alias), event: id('$', event), via })
            }
            ["r", alias, ..] => Some(MatrixLink::Room { room: id('#', alias), via }),
            ["roomid", room, "e", event, ..] => {
                Some(MatrixLink::Event { room: id('!', room), event: id('$', event), via })
            }
            ["roomid", room, ..] => Some(MatrixLink::Room { room: id('!', room), via }),
            _ => None,
        };
    }
    if s.contains(':') {
        return from_ids(s, None, Vec::new());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_matrix_to_and_uris() {
        assert_eq!(
            parse_matrix_link("https://matrix.to/#/%23matrix%3Amatrix.org"),
            Some(MatrixLink::Room { room: "#matrix:matrix.org".into(), via: vec![] })
        );
        assert_eq!(
            parse_matrix_link("https://matrix.to/#/!abc:example.org/$ev1?via=example.org&via=matrix.org"),
            Some(MatrixLink::Event {
                room: "!abc:example.org".into(),
                event: "$ev1".into(),
                via: vec!["example.org".into(), "matrix.org".into()]
            })
        );
        assert_eq!(
            parse_matrix_link("https://matrix.to/#/@alice:example.org"),
            Some(MatrixLink::User("@alice:example.org".into()))
        );
        assert_eq!(
            parse_matrix_link("matrix:r/somewhere:example.org?via=example.org"),
            Some(MatrixLink::Room { room: "#somewhere:example.org".into(), via: vec!["example.org".into()] })
        );
        assert_eq!(parse_matrix_link("matrix:u/bob:example.org"), Some(MatrixLink::User("@bob:example.org".into())));
        assert_eq!(
            parse_matrix_link("#room:server"),
            Some(MatrixLink::Room { room: "#room:server".into(), via: vec![] })
        );
        assert_eq!(parse_matrix_link("hello"), None);
    }
}

/// The terms page to accept when a server refuses a request with `M_CONSENT_NOT_GIVEN` (it puts
/// the address in the error message, e.g. matrix.org's "You must review and agree to our terms
/// and conditions at https://…").
pub fn consent_uri(error: &str) -> Option<String> {
    if !error.contains("M_CONSENT_NOT_GIVEN") && !error.to_lowercase().contains("terms and conditions") {
        return None;
    }
    let start = error.find("https://").or_else(|| error.find("http://"))?;
    let url: String = error[start..].chars().take_while(|c| !c.is_whitespace() && *c != '"').collect();
    Some(url.trim_end_matches(['.', ',', ')', ']']).to_owned())
}

#[cfg(test)]
mod consent_tests {
    use super::consent_uri;

    #[test]
    fn finds_terms() {
        let e = "the server returned an error: [403 / M_CONSENT_NOT_GIVEN] You must review and agree to our terms \
                 and conditions at https://matrix.org/_matrix/consent?u=x&h=y.";
        assert_eq!(consent_uri(e).as_deref(), Some("https://matrix.org/_matrix/consent?u=x&h=y"));
        assert_eq!(consent_uri("[429 / M_LIMIT_EXCEEDED] slow down at https://x"), None);
    }
}
