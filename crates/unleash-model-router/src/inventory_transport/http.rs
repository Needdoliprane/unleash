// SPDX-License-Identifier: Apache-2.0
//! Restricted HTTP/1 response framing. No decompression, redirect or retry.

use tokio::io::{AsyncRead, AsyncReadExt};

use super::InventoryError;

const MAX_HEAD: usize = 16_384;
const MAX_HEADERS: usize = 64;
const MAX_CHUNK_LINE: usize = 128;

type BodyObserver<'a> = dyn FnMut(&[u8]) -> Result<(), InventoryError> + Send + 'a;

pub(super) struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

enum Framing {
    Length(usize),
    Chunked,
    UntilClosed,
}

/// Closed read error for NDJSON chat framing distinguishing definite HTTP 4xx/5xx refusals
/// from ambiguous network or framing interruptions (`F-RES-01`).
pub(crate) enum NdjsonReadError {
    /// Server returned an explicit HTTP 4xx/5xx error status before streaming NDJSON.
    HttpError(u16),
    /// Any other transport, redirect, limit, or framing failure.
    Other(InventoryError),
}

fn framing_status(head: &[u8], media: Option<&[u8]>) -> Result<(u16, Framing), NdjsonReadError> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    if !response
        .parse(head)
        .map_err(|_| NdjsonReadError::Other(InventoryError::InvalidResponse))?
        .is_complete()
    {
        return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
    }
    let code = response
        .code
        .ok_or(NdjsonReadError::Other(InventoryError::InvalidResponse))?;
    if (300..400).contains(&code) {
        return Err(NdjsonReadError::Other(InventoryError::RedirectRejected));
    }
    if (400..600).contains(&code) {
        return Err(NdjsonReadError::HttpError(code));
    }
    if code != 200 {
        return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
    }
    let mut length = None;
    let mut chunked = false;
    let mut matched_media = false;
    for header in response.headers {
        if let Some(expected) = media
            && header.name.eq_ignore_ascii_case("content-type")
        {
            let value = header.value.split(|byte| *byte == b';').next();
            if matched_media
                || !value.is_some_and(|value| value.trim_ascii().eq_ignore_ascii_case(expected))
            {
                return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
            }
            matched_media = true;
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if header.value.is_empty()
                || !header.value.iter().all(u8::is_ascii_digit)
                || length.is_some()
            {
                return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
            }
            length = Some(
                std::str::from_utf8(header.value)
                    .map_err(|_| NdjsonReadError::Other(InventoryError::InvalidResponse))?
                    .parse::<usize>()
                    .map_err(|_| NdjsonReadError::Other(InventoryError::InvalidResponse))?,
            );
        }
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !header.value.eq_ignore_ascii_case(b"chunked") {
                return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
            }
            chunked = true;
        }
        if header.name.eq_ignore_ascii_case("content-encoding")
            && !header.value.eq_ignore_ascii_case(b"identity")
        {
            return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
        }
    }
    if (chunked && length.is_some()) || (media.is_some() && !matched_media) {
        return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
    }
    Ok((
        code,
        if chunked {
            Framing::Chunked
        } else {
            length.map_or(Framing::UntilClosed, Framing::Length)
        },
    ))
}

fn framing(head: &[u8], media: Option<&[u8]>) -> Result<(u16, Framing), InventoryError> {
    framing_status(head, media).map_err(|err| match err {
        NdjsonReadError::HttpError(_) => InventoryError::InvalidResponse,
        NdjsonReadError::Other(inv) => inv,
    })
}

async fn read_line<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    bound: usize,
) -> Result<Vec<u8>, InventoryError> {
    let mut bytes = Vec::new();
    loop {
        let byte = stream
            .read_u8()
            .await
            .map_err(|_| InventoryError::InvalidResponse)?;
        bytes.push(byte);
        if bytes.len() > bound {
            return Err(InventoryError::InvalidResponse);
        }
        if bytes.ends_with(b"\r\n") {
            bytes.truncate(bytes.len() - 2);
            return Ok(bytes);
        }
    }
}

async fn exact_bytes<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    body: &mut Vec<u8>,
    length: usize,
    bound: usize,
    observer: &mut BodyObserver<'_>,
) -> Result<(), InventoryError> {
    let end = body
        .len()
        .checked_add(length)
        .filter(|end| *end <= bound)
        .ok_or(InventoryError::ResponseTooLarge)?;
    body.try_reserve(length)
        .map_err(|_| InventoryError::Unavailable)?;
    let mut buffer = [0; 4096];
    while body.len() < end {
        let take = (end - body.len()).min(buffer.len());
        let target = buffer
            .get_mut(..take)
            .ok_or(InventoryError::InvalidResponse)?;
        let read = stream
            .read(target)
            .await
            .map_err(|_| InventoryError::InvalidResponse)?;
        if read == 0 {
            return Err(InventoryError::InvalidResponse);
        }
        let bytes = buffer.get(..read).ok_or(InventoryError::InvalidResponse)?;
        observer(bytes)?;
        body.extend_from_slice(bytes);
    }
    Ok(())
}

async fn chunks<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    bound: usize,
    observer: &mut BodyObserver<'_>,
) -> Result<Vec<u8>, InventoryError> {
    let mut body = Vec::new();
    loop {
        let line = read_line(stream, MAX_CHUNK_LINE).await?;
        // Extensions and trailers are outside this first qualified dialect.
        if line.is_empty() || !line.iter().all(u8::is_ascii_hexdigit) {
            return Err(InventoryError::InvalidResponse);
        }
        let length = usize::from_str_radix(
            std::str::from_utf8(&line).map_err(|_| InventoryError::InvalidResponse)?,
            16,
        )
        .map_err(|_| InventoryError::InvalidResponse)?;
        if length == 0 {
            if !read_line(stream, MAX_HEAD).await?.is_empty() {
                return Err(InventoryError::InvalidResponse);
            }
            return Ok(body);
        }
        exact_bytes(stream, &mut body, length, bound, observer).await?;
        let mut delimiter = [0; 2];
        stream
            .read_exact(&mut delimiter)
            .await
            .map_err(|_| InventoryError::InvalidResponse)?;
        if delimiter != *b"\r\n" {
            return Err(InventoryError::InvalidResponse);
        }
    }
}

pub(super) async fn read_response<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    bound: usize,
) -> Result<Response, InventoryError> {
    let mut ignore = |_: &[u8]| Ok(());
    read_with_media(stream, bound, None, &mut ignore).await
}

pub(crate) async fn read_ndjson_body<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    bound: usize,
) -> Result<Vec<u8>, NdjsonReadError> {
    let mut ignore = |_: &[u8]| Ok(());
    read_ndjson_body_observed(stream, bound, &mut ignore).await
}

/// Report only decoded HTTP body fragments; framing bytes never become model content.
pub(crate) async fn read_ndjson_body_observed<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    bound: usize,
    observer: &mut BodyObserver<'_>,
) -> Result<Vec<u8>, NdjsonReadError> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(
            stream
                .read_u8()
                .await
                .map_err(|_| NdjsonReadError::Other(InventoryError::InvalidResponse))?,
        );
        if head.len() > MAX_HEAD {
            return Err(NdjsonReadError::Other(InventoryError::InvalidResponse));
        }
    }
    let (_status, framing) = framing_status(&head, Some(b"application/x-ndjson"))?;
    read_body_for_framing(stream, framing, bound, observer)
        .await
        .map_err(NdjsonReadError::Other)
}

async fn read_body_for_framing<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    framing: Framing,
    bound: usize,
    observer: &mut BodyObserver<'_>,
) -> Result<Vec<u8>, InventoryError> {
    match framing {
        Framing::Length(length) => {
            let mut body = Vec::new();
            exact_bytes(stream, &mut body, length, bound, observer).await?;
            Ok(body)
        }
        Framing::Chunked => chunks(stream, bound, observer).await,
        Framing::UntilClosed => {
            let mut body = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let length = stream
                    .read(&mut buffer)
                    .await
                    .map_err(|_| InventoryError::InvalidResponse)?;
                if length == 0 {
                    break;
                }
                let bytes = buffer
                    .get(..length)
                    .ok_or(InventoryError::InvalidResponse)?;
                if body
                    .len()
                    .checked_add(bytes.len())
                    .is_none_or(|end| end > bound)
                {
                    return Err(InventoryError::ResponseTooLarge);
                }
                observer(bytes)?;
                body.extend_from_slice(bytes);
            }
            Ok(body)
        }
    }
}

async fn read_with_media<S: AsyncRead + Unpin + ?Sized>(
    stream: &mut S,
    bound: usize,
    media: Option<&[u8]>,
    observer: &mut BodyObserver<'_>,
) -> Result<Response, InventoryError> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(
            stream
                .read_u8()
                .await
                .map_err(|_| InventoryError::InvalidResponse)?,
        );
        if head.len() > MAX_HEAD {
            return Err(InventoryError::InvalidResponse);
        }
    }
    let (status, framing) = framing(&head, media)?;
    let body = read_body_for_framing(stream, framing, bound, observer).await?;
    Ok(Response { status, body })
}

#[cfg(test)]
mod tests {
    use super::read_response;
    use crate::inventory_transport::InventoryError;

    #[tokio::test]
    async fn t_f012_013_inventory_ambiguous_framing_never_yields_a_body() {
        for wire in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
                .as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nContent-Length: 13\r\n\r\n{\"models\":[]}"
                .as_slice(),
        ] {
            let mut stream = wire;
            assert!(matches!(
                read_response(&mut stream, 128).await,
                Err(InventoryError::InvalidResponse)
            ));
        }
    }

    #[tokio::test]
    async fn t_f012_013_inventory_interrupted_framing_never_yields_a_body() {
        for wire in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n{\"models\":[]}".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nd\r\n{\"models\":[]}".as_slice(),
        ] {
            let mut stream = wire;
            assert!(matches!(
                read_response(&mut stream, 128).await,
                Err(InventoryError::InvalidResponse)
            ));
        }
    }

    #[tokio::test]
    async fn t_f012_013_inventory_does_not_decompress_an_encoded_body() {
        let mut stream = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 13\r\n\r\n{\"models\":[]}".as_slice();
        assert!(matches!(
            read_response(&mut stream, 128).await,
            Err(InventoryError::InvalidResponse)
        ));
    }

    #[tokio::test]
    async fn t_f012_013_inventory_chunked_body_at_bound_is_complete() -> Result<(), InventoryError>
    {
        let mut stream = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nd\r\n{\"models\":[]}\r\n0\r\n\r\n".as_slice();
        let response = read_response(&mut stream, 13).await?;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, br#"{"models":[]}"#);
        Ok(())
    }
}
