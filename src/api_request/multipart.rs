use crate::{RwError, RwResult};
use std::{
    io::{Read, Write},
    path::PathBuf,
};

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789AB";

// The value is a filename for file parts. A path takes the place of an in-memory buffer.
pub type Field = (String, String, Option<(String, Option<PathBuf>, Vec<u8>)>);

fn escape(name: &str) -> String {
    name.replace('\r', "%0D")
        .replace('\n', "%0A")
        .replace('"', "%22")
}

pub(super) fn encode(fields: Vec<Field>) -> RwResult<(String, Vec<u8>)> {
    let mut random = [0; 16];
    crate::fill_random(&mut random)?;
    let mut boundary = String::from("----WebKitFormBoundary");
    boundary.extend(random.map(|b| ALPHABET[usize::from(b & 63)] as char));
    let mut body = Vec::new();
    for (name, value, file) in fields {
        let name = escape(&name.replace("\r\n", "\n").replace(['\r', '\n'], "\r\n"));
        write!(
            body,
            "--{boundary}\r\ncontent-disposition: form-data; name=\"{name}\""
        )?;
        if let Some((mime, path, bytes)) = file {
            if mime.chars().any(char::is_control) {
                return Err(RwError::Message(format!(
                    "Invalid media type for multipart field '{name}'"
                )));
            }
            write!(
                body,
                "; filename=\"{}\"\r\ncontent-type: {mime}\r\n\r\n",
                escape(&value)
            )?;
            if let Some(path) = path {
                std::fs::File::open(path)?.read_to_end(&mut body)?;
            } else {
                body.extend(bytes);
            }
        } else {
            write!(body, "\r\n\r\n{value}")?;
        }
        body.extend(b"\r\n");
    }
    write!(body, "--{boundary}--\r\n")?;
    Ok((format!("multipart/form-data; boundary={boundary}"), body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        let bad = (
            "upload".into(),
            "file".into(),
            Some(("text/plain\r\nX: x".into(), None, vec![])),
        );
        assert!(encode(vec![bad])
            .unwrap_err()
            .to_string()
            .contains("upload"));
        for fields in [
            vec![],
            vec![
                ("a".into(), "".into(), None),
                ("a".into(), "x\ny".into(), None),
                (
                    "b\r\n\"\nc".into(),
                    "f\r\"".into(),
                    Some(("text/plain".into(), None, b"file".to_vec())),
                ),
            ],
        ] {
            let empty = fields.is_empty();
            let (mime, bytes) = encode(fields).unwrap();
            let body = String::from_utf8(bytes).unwrap();
            let boundary = mime.strip_prefix("multipart/form-data; boundary=").unwrap();
            assert!(boundary.starts_with("----WebKitFormBoundary"));
            assert_eq!(boundary.len(), 38);
            let end = format!("--{boundary}--\r\n");
            if empty {
                assert_eq!(body, end);
            } else {
                let field =
                    format!("--{boundary}\r\ncontent-disposition: form-data; name=\"a\"\r\n\r\n");
                assert_eq!(body,format!("{field}\r\n{field}x\ny\r\n--{boundary}\r\ncontent-disposition: form-data; name=\"b%0D%0A%22%0D%0Ac\"; filename=\"f%0D%22\"\r\ncontent-type: text/plain\r\n\r\nfile\r\n{end}"));
            }
        }
    }
}
