//! gRPC-web framing: a flag byte, a big-endian length and a payload per frame.
//! 0x00 is the message, 0x80 the text trailers. An error may arrive as headers only.

use percent_encoding::percent_decode_str;

const TRAILERS_FRAME: u8 = 0x80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcWebError {
    pub grpc_status: i32,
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

impl GrpcWebError {
    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self {
            grpc_status: 14,
            message: message.into(),
            http_status: None,
        }
    }
}

pub fn encode_frame(message: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + message.len());
    frame.push(0);
    frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
    frame.extend_from_slice(message);
    frame
}

fn parse_trailers(text: &str) -> (Option<i32>, String) {
    let (mut status, mut message) = (None, String::new());
    for (key, value) in text.split("\r\n").filter_map(|line| line.split_once(':')) {
        match key.trim().to_ascii_lowercase().as_str() {
            // Unreadable is still a status, and not a success.
            "grpc-status" => status = Some(value.trim().parse().unwrap_or(2)),
            "grpc-message" => {
                message = percent_decode_str(value.trim())
                    .decode_utf8_lossy()
                    .into_owned();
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
        let grpc_status = if text.trim().is_empty() {
            0
        } else {
            text.trim().parse().unwrap_or(2)
        };
        if grpc_status != 0 {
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
            grpc_status: if matches!(status, 401 | 403) { 16 } else { 2 },
            message: format!("HTTP {status}"),
            http_status: Some(status),
        });
    }

    let mut message = None;
    let mut has_status = header_status.is_some();
    let mut rest = body;
    while let [flag, a, b, c, d, tail @ ..] = rest {
        let length = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
        let (payload, next) = tail.split_at(length.min(tail.len()));
        rest = next;
        if *flag == 0 {
            message = Some(payload);
        } else if flag & TRAILERS_FRAME != 0 {
            if let (Some(grpc_status), message) = parse_trailers(&String::from_utf8_lossy(payload))
            {
                has_status = true;
                if grpc_status != 0 {
                    return Err(GrpcWebError {
                        grpc_status,
                        message,
                        http_status: None,
                    });
                }
            }
        }
    }
    message.map(<[u8]>::to_vec).ok_or_else(|| GrpcWebError {
        grpc_status: 2,
        message: "response contained no message frame".into(),
        http_status: (!has_status).then_some(status),
    })
}
