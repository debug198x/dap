//! The framing that DAP uses: a `Content-Length` header, then JSON.

use std::io::{self, BufRead, Write};

use serde_json::Value;

/// Far more than any request an editor sends.
const LARGEST: usize = 16 * 1024 * 1024;

/// The next message, or `None` when the editor has closed its end.
pub fn read(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            if length.is_some() {
                break;
            }
            continue;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length
        .filter(|length| *length <= LARGEST)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "message too long"))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

pub fn write(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_survive_a_round_trip() {
        let mut bytes = Vec::new();
        write(&mut bytes, &json!({"seq": 1, "text": "é"})).unwrap();
        write(&mut bytes, &json!({"seq": 2})).unwrap();
        let mut input = &bytes[..];
        assert_eq!(read(&mut input).unwrap().unwrap()["text"], "é");
        assert_eq!(read(&mut input).unwrap().unwrap()["seq"], 2);
        assert!(read(&mut input).unwrap().is_none());
    }

    #[test]
    fn a_bad_length_is_an_error() {
        for header in [
            "Content-Length: 99999999999\r\n\r\n",
            "Content-Length: 5\r\n\r\n{}",
        ] {
            assert!(read(&mut header.as_bytes()).is_err(), "{header}");
        }
    }
}
