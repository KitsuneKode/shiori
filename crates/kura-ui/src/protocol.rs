use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Chip {
    pub id: String,
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub raw: String,
    pub span: [usize; 2],
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Origin {
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct MatchInfo {
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub ranges: Vec<[usize; 2]>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Hit {
    pub id: i64,
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime: i64,
    #[serde(default)]
    pub origin_label: String,
    #[serde(default)]
    pub origin: Option<Origin>,
    #[serde(default, rename = "match")]
    pub match_info: MatchInfo,
    #[serde(default)]
    pub thumb: Option<String>,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Failure {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub detail: String,
}

impl Failure {
    pub fn new(message: impl Into<String>, detail: impl Into<String>) -> Failure {
        Failure {
            message: message.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Hello {
        version: u64,
        caps: Vec<String>,
    },
    Result {
        id: u64,
        chips: Vec<Chip>,
        hits: Vec<Hit>,
        error: Option<Failure>,
    },
    Thumb {
        id: u64,
        hit_id: i64,
        file: String,
    },
    Dups {
        id: u64,
        path: String,
        paths: Vec<String>,
        error: Option<Failure>,
    },
    Trashed {
        path: String,
        removed: bool,
    },
    Error {
        failure: Failure,
        fatal: bool,
    },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Tagged {
    Result {
        id: u64,
        #[serde(default)]
        chips: Vec<Chip>,
        #[serde(default)]
        hits: Vec<Hit>,
        #[serde(default)]
        error: Option<Failure>,
    },
    Thumb {
        id: u64,
        #[serde(rename = "hitId")]
        hit_id: i64,
        file: String,
    },
    Dups {
        id: u64,
        #[serde(default)]
        path: String,
        #[serde(default)]
        paths: Vec<String>,
        #[serde(default)]
        error: Option<Failure>,
    },
    Trashed {
        path: String,
        #[serde(default)]
        removed: bool,
    },
    Error {
        #[serde(default)]
        message: String,
        #[serde(default)]
        detail: String,
        #[serde(default)]
        fatal: bool,
    },
}

#[derive(Deserialize)]
struct Hello {
    kura: u64,
    #[serde(default)]
    caps: Vec<String>,
}

pub fn parse_line(line: &str) -> Option<Message> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if let Ok(tagged) = serde_json::from_str::<Tagged>(line) {
        return Some(match tagged {
            Tagged::Result {
                id,
                chips,
                hits,
                error,
            } => Message::Result {
                id,
                chips,
                hits,
                error,
            },
            Tagged::Thumb { id, hit_id, file } => Message::Thumb { id, hit_id, file },
            Tagged::Dups {
                id,
                path,
                paths,
                error,
            } => Message::Dups {
                id,
                path,
                paths,
                error,
            },
            Tagged::Trashed { path, removed } => Message::Trashed { path, removed },
            Tagged::Error {
                message,
                detail,
                fatal,
            } => Message::Error {
                failure: Failure { message, detail },
                fatal,
            },
        });
    }
    serde_json::from_str::<Hello>(line)
        .ok()
        .map(|h| Message::Hello {
            version: h.kura,
            caps: h.caps,
        })
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request<'a> {
    Query {
        id: u64,
        text: &'a str,
        removed: &'a [String],
        limit: usize,
    },
    Opened {
        path: &'a str,
    },
    Dups {
        id: u64,
        path: &'a str,
    },
    Trash {
        path: &'a str,
    },
}

impl Request<'_> {
    pub fn to_line(&self) -> String {
        let mut s = serde_json::to_string(self).unwrap_or_default();
        s.push('\n');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hello() {
        let m = parse_line(r#"{"kura":1,"caps":["query","chips","thumbs","opened","dups"]}"#);
        assert_eq!(
            m,
            Some(Message::Hello {
                version: 1,
                caps: vec![
                    "query".into(),
                    "chips".into(),
                    "thumbs".into(),
                    "opened".into(),
                    "dups".into()
                ],
            })
        );
    }

    #[test]
    fn parses_result_with_and_without_origin() {
        let line = r#"{"op":"result","id":7,"chips":[{"id":"kind:pdf","kind":"kind","label":"Type: pdf","raw":"pdfs","span":[0,4]}],"hits":[{"id":3,"path":"/h/a.pdf","name":"a.pdf","kind":"pdf","mime":"application/pdf","size":10,"mtime":5,"origin_label":"WhatsApp","origin":{"kind":"whatsapp","label":"WhatsApp"},"match":{"field":"name","ranges":[[0,1]]},"thumb":null,"snippet":"","score":1.5},{"id":4,"path":"/h/b","name":"b","kind":"other","mime":"","size":0,"mtime":0,"origin_label":"","match":{"field":"path","ranges":[]},"thumb":"/t.png","snippet":"x","score":0.0}]}"#;
        let Some(Message::Result {
            id,
            chips,
            hits,
            error,
        }) = parse_line(line)
        else {
            panic!("not a result");
        };
        assert_eq!(error, None);
        assert_eq!(id, 7);
        assert_eq!(chips[0].id, "kind:pdf");
        assert_eq!(chips[0].span, [0, 4]);
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].origin.as_ref().map(|o| o.kind.as_str()),
            Some("whatsapp")
        );
        assert_eq!(hits[0].match_info.ranges, vec![[0, 1]]);
        assert!(hits[1].origin.is_none());
        assert_eq!(hits[1].thumb.as_deref(), Some("/t.png"));
    }

    #[test]
    fn parses_thumb_dups_error_and_rejects_garbage() {
        assert_eq!(
            parse_line(r#"{"op":"thumb","id":2,"hitId":9,"file":"/x.png"}"#),
            Some(Message::Thumb {
                id: 2,
                hit_id: 9,
                file: "/x.png".into()
            })
        );
        assert_eq!(
            parse_line(r#"{"op":"dups","id":3,"path":"/a","paths":["/a","/b"]}"#),
            Some(Message::Dups {
                id: 3,
                path: "/a".into(),
                paths: vec!["/a".into(), "/b".into()],
                error: None
            })
        );
        assert_eq!(
            parse_line(r#"{"op":"error","message":"bad"}"#),
            Some(Message::Error {
                failure: Failure::new("bad", ""),
                fatal: false
            })
        );
        assert_eq!(
            parse_line(
                r#"{"op":"error","message":"Couldn't open the index","detail":"disk I/O error","fatal":true}"#
            ),
            Some(Message::Error {
                failure: Failure::new("Couldn't open the index", "disk I/O error"),
                fatal: true
            })
        );
        assert_eq!(parse_line("not json"), None);
        assert_eq!(parse_line("   "), None);
        assert_eq!(parse_line(r#"{"op":"mystery"}"#), None);
    }

    #[test]
    fn serializes_requests_as_single_lines() {
        let removed = vec!["origin:gmail".to_string()];
        let q = Request::Query {
            id: 4,
            text: "pdf \"x\"\nnew",
            removed: &removed,
            limit: 40,
        }
        .to_line();
        assert!(q.ends_with('\n'));
        assert_eq!(q.matches('\n').count(), 1);
        let v: serde_json::Value = serde_json::from_str(q.trim()).unwrap();
        assert_eq!(v["op"], "query");
        assert_eq!(v["text"], "pdf \"x\"\nnew");
        assert_eq!(v["removed"][0], "origin:gmail");
        let o: serde_json::Value =
            serde_json::from_str(Request::Opened { path: "/a b" }.to_line().trim()).unwrap();
        assert_eq!(o, serde_json::json!({"op":"opened","path":"/a b"}));
        let d: serde_json::Value =
            serde_json::from_str(Request::Dups { id: 1, path: "/a" }.to_line().trim()).unwrap();
        assert_eq!(d, serde_json::json!({"op":"dups","id":1,"path":"/a"}));
        let t: serde_json::Value =
            serde_json::from_str(Request::Trash { path: "/a" }.to_line().trim()).unwrap();
        assert_eq!(t, serde_json::json!({"op":"trash","path":"/a"}));
    }

    #[test]
    fn parses_query_failures_as_results_with_an_error() {
        let line = r#"{"op":"result","id":5,"chips":[],"hits":[],"error":{"message":"Couldn't search the index","detail":"SQL logic error"}}"#;
        assert_eq!(
            parse_line(line),
            Some(Message::Result {
                id: 5,
                chips: vec![],
                hits: vec![],
                error: Some(Failure::new("Couldn't search the index", "SQL logic error")),
            })
        );
    }

    #[test]
    fn parses_trash_acknowledgement() {
        assert_eq!(
            parse_line(r#"{"op":"trashed","path":"/a","removed":true}"#),
            Some(Message::Trashed {
                path: "/a".into(),
                removed: true
            })
        );
    }
}
