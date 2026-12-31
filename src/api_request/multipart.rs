use crate::RwResult;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789AB";

// The second item is a field value or, when a MIME type is present, a file name.
pub(crate) type Field = (String, String, Option<String>);

fn escape(name: &str) -> String {
    name.replace('\r', "%0D")
        .replace('\n', "%0A")
        .replace('"', "%22")
}

/// Each gap between chunks belongs to one file buffer retained by the caller.
pub(crate) fn encode(fields: Vec<Field>) -> RwResult<(String, Vec<String>)> {
    let mut random = [0; 16];
    crate::fill_random(&mut random)?;
    let mut boundary = String::from("----WebKitFormBoundary");
    boundary.extend(random.map(|b| ALPHABET[usize::from(b & 63)] as char));
    let mut chunks = Vec::new();
    let mut text = String::new();
    for (name, value, mime) in fields {
        let name = name.replace("\r\n", "\n").replace(['\r', '\n'], "\r\n");
        text.push_str(&format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"{}\"",
            escape(&name)
        ));
        if let Some(mime) = mime {
            text.push_str(&format!(
                "; filename=\"{}\"\r\ncontent-type: {mime}\r\n\r\n",
                escape(&value)
            ));
            chunks.push(std::mem::take(&mut text));
        } else {
            text.push_str("\r\n\r\n");
            text.push_str(&value);
        }
        text.push_str("\r\n");
    }
    text.push_str(&format!("--{boundary}--\r\n"));
    chunks.push(text);
    Ok((format!("multipart/form-data; boundary={boundary}"), chunks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        for fields in [
            vec![],
            vec![
                ("a".into(), "".into(), None),
                ("a".into(), "x\ny".into(), None),
                (
                    "b\r\n\"\nc".into(),
                    "f\r\"".into(),
                    Some("text/plain".into()),
                ),
            ],
        ] {
            let empty = fields.is_empty();
            let (mime, chunks) = encode(fields).unwrap();
            let boundary = mime.strip_prefix("multipart/form-data; boundary=").unwrap();
            assert!(boundary.starts_with("----WebKitFormBoundary"));
            assert_eq!(boundary.len(), 38);
            let end = format!("--{boundary}--\r\n");
            if empty {
                assert_eq!(chunks, [end]);
            } else {
                let field =
                    format!("--{boundary}\r\ncontent-disposition: form-data; name=\"a\"\r\n\r\n");
                assert_eq!(chunks, [
                    format!("{field}\r\n{field}x\ny\r\n--{boundary}\r\ncontent-disposition: form-data; name=\"b%0D%0A%22%0D%0Ac\"; filename=\"f%0D%22\"\r\ncontent-type: text/plain\r\n\r\n"),
                    format!("\r\n{end}"),
                ]);
            }
        }
    }
}
