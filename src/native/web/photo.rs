//! The photo form is the only request allowed beyond the small text-form
//! limit. Slot acquisition precedes allocation or reading of the full body.
use super::{BAD, FORBIDDEN, MAX_HEAD, Parsed};
use crate::native::qr;
use futures_lite::{future::block_on, io::AsyncReadExt, stream};
use multer::{Constraints, Multipart, SizeLimit, bytes::Bytes};
use zeroize::Zeroizing;

pub(super) type Decode = fn(&[u8]) -> Option<Zeroizing<String>>;

const MAX_BODY: usize = qr::MAX_PHOTO + MAX_HEAD;

#[derive(PartialEq, Eq)]
pub(super) struct Upload {
    boundary: String,
    length: usize,
    body: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Upload([redacted])")
    }
}

impl Upload {
    pub(super) fn new(content_type: &str, length: usize, prefix: &[u8]) -> Parsed<Self> {
        if length > MAX_BODY {
            return Err("413 Content Too Large");
        }
        let boundary = multer::parse_boundary(content_type).map_err(|_| BAD)?;
        if length == 0 || prefix.len() > length || !(1..=70).contains(&boundary.len()) {
            return Err(BAD);
        }
        Ok(Self {
            boundary,
            length,
            body: Zeroizing::new(prefix.to_vec()),
        })
    }

    pub(super) async fn receive(
        &mut self,
        reader: &mut (impl futures_lite::io::AsyncRead + Unpin),
    ) -> Parsed<()> {
        let already = self.body.len();
        self.body.resize(self.length, 0);
        reader
            .read_exact(&mut self.body[already..])
            .await
            .map_err(|_| BAD)
    }

    async fn extract(self, token: &str) -> Parsed<Bytes> {
        let limits = SizeLimit::new()
            .whole_stream(MAX_BODY as u64)
            .per_field(qr::MAX_PHOTO as u64)
            .for_field("csrf", 32);
        let constraints = Constraints::new()
            .allowed_fields(vec!["csrf", "photo"])
            .size_limit(limits);
        let stream = stream::once(Ok::<_, std::io::Error>(Bytes::from_owner(self.body)));
        let mut form = Multipart::with_constraints(stream, self.boundary, constraints);
        let csrf = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
        if csrf.name() != Some("csrf")
            || csrf.file_name().is_some()
            || token.is_empty()
            || csrf.bytes().await.map_err(|_| BAD)?.as_ref() != token.as_bytes()
        {
            return Err(FORBIDDEN);
        }
        let file = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
        if file.name() != Some("photo") {
            return Err(BAD);
        }
        // Treat the filename and media type as untrusted. Only the decoder
        // inspects the actual file format, entirely in memory.
        let bytes = file.bytes().await.map_err(|_| BAD)?;
        if bytes.is_empty() || form.next_field().await.map_err(|_| BAD)?.is_some() {
            return Err(BAD);
        }
        Ok(bytes)
    }

    pub(super) async fn decode(
        self,
        token: &str,
        decode: Decode,
    ) -> Parsed<Option<Zeroizing<String>>> {
        let token = token.to_owned();
        blocking::unblock(move || {
            let bytes = block_on(self.extract(&token))?;
            Ok(decode(&bytes))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::io::Cursor;

    const TYPE: &str = "multipart/form-data; boundary=----test-label";
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const PHOTO: &[u8] = b"\x89PNG\r\n\x1a\n\x00\xff\x00\x11binary\r\n";

    fn upload(copies: usize) -> Vec<u8> {
        let mut bytes = format!(
            "------test-label\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\n{TOKEN}\r\n"
        )
        .into_bytes();
        for _ in 0..copies {
            bytes.extend_from_slice(b"------test-label\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"private.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n");
            bytes.extend_from_slice(PHOTO);
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(b"------test-label--\r\n");
        bytes
    }

    #[test]
    fn photo_is_binary_exact_across_split_reads() {
        block_on(async {
            let body = upload(1);
            for split in [0, 20, body.len() - 2, body.len()] {
                let mut form = Upload::new(TYPE, body.len(), &body[..split]).unwrap();
                form.receive(&mut Cursor::new(&body[split..]))
                    .await
                    .unwrap();
                assert!(!format!("{form:?}").contains("private"));
                assert_eq!(form.extract(TOKEN).await.unwrap().as_ref(), PHOTO);
            }
        })
    }

    #[test]
    fn require_one_photo_a_current_form_and_a_bounded_upload() {
        block_on(async {
            for n in [0, 2] {
                let body = upload(n);
                let req = Upload::new(TYPE, body.len(), &body).unwrap();
                assert!(req.extract(TOKEN).await.is_err());
            }
            let body = upload(1);
            let req = Upload::new(TYPE, body.len(), &body).unwrap();
            assert_eq!(req.extract("expired").await, Err(FORBIDDEN));
            assert!(Upload::new("image/jpeg", body.len(), &body).is_err());
            assert!(Upload::new(TYPE, MAX_BODY + 1, &[]).is_err());
            assert!(Upload::new(TYPE, body.len() - 1, &body).is_err());
            let mut cut = Upload::new(TYPE, body.len(), &[]).unwrap();
            assert!(cut.receive(&mut Cursor::new(&body[..50])).await.is_err());
        })
    }
}
