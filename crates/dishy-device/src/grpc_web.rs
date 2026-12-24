//! gRPC-web framing: a flag byte, a big-endian length and a payload per frame.
//! 0x00 is the message, 0x80 the text trailers. An error may arrive as headers only.

use percent_encoding::percent_decode_str;

const TRAILERS_FRAME: u8 = 0x80;

#[derive(Debug, Clone, PartialEq)]
pub struct GrpcWebError {
    /// A whole number from any real device. Read as JavaScript reads numbers, so a
    /// status that makes no sense is NaN, and never mistaken for success.
    pub grpc_status: f64,
    pub message: String,
    /// Set when the reply carried no gRPC status, so whatever answered is not a
    /// Starlink device.
    pub http_status: Option<u16>,
}

impl std::fmt::Display for GrpcWebError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "grpc-web call failed (status {}): {}",
            self.grpc_status, self.message
        )
    }
}
impl std::error::Error for GrpcWebError {}

pub fn encode_frame(message: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + message.len());
    frame.push(0);
    frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
    frame.extend_from_slice(message);
    frame
}

fn status_number(text: &str) -> f64 {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    match digits {
        "" if text.is_empty() => 0.0,
        "Infinity" => text.replace("Infinity", "inf").parse().unwrap_or(f64::NAN),
        // Rust would also take "inf" and "nan", which JavaScript does not.
        _ if digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') => {
            text.parse().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

/// The text as sent where it is not valid percent-encoding, so that an odd message
/// never costs us the status beside it.
fn percent_decoded(text: &str) -> String {
    let valid = text.split('%').skip(1).all(|rest| {
        rest.as_bytes()
            .get(..2)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
    });
    match percent_decode_str(text).decode_utf8() {
        Ok(decoded) if valid => decoded.into_owned(),
        _ => text.to_owned(),
    }
}

fn parse_trailers(text: &str) -> (Option<f64>, String) {
    let (mut status, mut message) = (None, String::new());
    for (key, value) in text.split("\r\n").filter_map(|line| line.split_once(':')) {
        match key.trim().to_ascii_lowercase().as_str() {
            "grpc-status" => status = Some(status_number(value)),
            "grpc-message" => {
                message = percent_decoded(value.trim());
            }
            _ => {}
        }
    }
    (status, message)
}

/// The message in an HTTP reply, or the failure it reports.
pub fn decode_reply(
    status: u16,
    header: impl Fn(&str) -> Option<String>,
    body: &[u8],
) -> Result<Vec<u8>, GrpcWebError> {
    let header_status = header("grpc-status");
    if let Some(text) = &header_status {
        let grpc_status = status_number(text);
        if grpc_status != 0.0 {
            let message = header("grpc-message").unwrap_or_else(|| "unknown error".into());
            return Err(GrpcWebError {
                grpc_status,
                message,
                http_status: None,
            });
        }
    }
    if !(200..300).contains(&status) {
        return Err(GrpcWebError {
            grpc_status: if matches!(status, 401 | 403) {
                16.0
            } else {
                2.0
            },
            message: format!("HTTP {status}"),
            http_status: Some(status),
        });
    }

    let mut message = None;
    let mut has_status = header_status.is_some();
    let mut rest = body;
    while let [flag, a, b, c, d, tail @ ..] = rest {
        let length = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
        if length > tail.len() && *flag == 0 {
            return Err(GrpcWebError {
                grpc_status: 2.0,
                message: "response was cut short".into(),
                http_status: None,
            });
        }
        let (payload, next) = tail.split_at(length.min(tail.len()));
        rest = next;
        if *flag == 0 {
            message = Some(payload);
        } else if flag & TRAILERS_FRAME != 0
            && let (Some(grpc_status), message) = parse_trailers(&String::from_utf8_lossy(payload))
        {
            has_status = true;
            if grpc_status != 0.0 {
                return Err(GrpcWebError {
                    grpc_status,
                    message,
                    http_status: None,
                });
            }
        }
    }
    message.map(<[u8]>::to_vec).ok_or_else(|| GrpcWebError {
        grpc_status: 2.0,
        message: "response contained no message frame".into(),
        http_status: (!has_status).then_some(status),
    })
}
