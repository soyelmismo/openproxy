//! Horde async submission polling logic.

use std::sync::Arc;
use std::time::Instant;

use http::HeaderValue;
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest,
};
use openproxy_types::images::{HordeAsyncSubmitResponse, HordeCheckResponse, HordeStatusResponse};
use openproxy_types::{CoreError, ImageData, ImageGenerationResponse, Result, ResultExt};

pub(crate) struct HordePollContext<'a> {
    pub(crate) request_id: &'a str,
    pub(crate) trace_id: &'a str,
    pub(crate) started: Instant,
    pub(crate) response_format: Option<&'a str>,
    pub(crate) has_alternatives: bool,
    pub(crate) zdr: bool,
}

pub(crate) async fn cancel_horde_job(
    upstream_client: &Arc<UpstreamClient>,
    base_url: &str,
    job_id: &str,
    auth_headers: &[(String, String)],
) {
    let cancel_url = format!("{base_url}/generate/status/{job_id}");
    let mut del_req = UpstreamRequest::delete(&cancel_url);
    for (k, v) in auth_headers {
        if let (Ok(name), Ok(val)) = (
            http::header::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            del_req.headers.insert(name, val);
        }
    }
    let _ = upstream_client
        .call(del_req, TimeoutProfile::Chat, CancellationToken::new())
        .await;
}

fn zeroize_horde_generation_item(item: &mut openproxy_types::images::HordeGenerationItem) {
    if let Some(s) = item.img.as_mut() {
        openproxy_types::zdr::zeroize_string(s);
    }
    if let Some(s) = item.worker_id.as_mut() {
        openproxy_types::zdr::zeroize_string(s);
    }
    if let Some(s) = item.worker_name.as_mut() {
        openproxy_types::zdr::zeroize_string(s);
    }
    if let Some(s) = item.model.as_mut() {
        openproxy_types::zdr::zeroize_string(s);
    }
    if let Some(s) = item.state.as_mut() {
        openproxy_types::zdr::zeroize_string(s);
    }
}

fn zeroize_horde_generations(
    queue: &mut std::collections::VecDeque<openproxy_types::images::HordeGenerationItem>,
) {
    for item in queue.iter_mut() {
        zeroize_horde_generation_item(item);
    }
    queue.clear();
}

fn zeroize_image_data_vec(items: &mut Vec<ImageData>) {
    for item in items.iter_mut() {
        if let Some(s) = item.b64_json.as_mut() {
            openproxy_types::zdr::zeroize_string(s);
        }
        if let Some(s) = item.url.as_mut() {
            openproxy_types::zdr::zeroize_string(s);
        }
        if let Some(s) = item.revised_prompt.as_mut() {
            openproxy_types::zdr::zeroize_string(s);
        }
    }
    items.clear();
}

fn zeroize_dynamic_image_opt(opt: &mut Option<image::DynamicImage>) {
    if let Some(img) = opt.take() {
        let mut raw = img.into_bytes();
        openproxy_types::zdr::zeroize_vec_u8(&mut raw);
    }
}

pub(crate) async fn poll_horde_image_generation(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    api_key: &str,
    initial_body: &[u8],
    ctx: HordePollContext<'_>,
) -> Result<ImageGenerationResponse> {
    let mut submit_resp: HordeAsyncSubmitResponse = if ctx.zdr {
        serde_json::from_slice(initial_body)
            .map_err(|_| CoreError::Parse("failed to parse horde submit response".into()))?
    } else {
        serde_json::from_slice(initial_body).ctx_parse("failed to parse horde submit response")?
    };

    let Some(job_id) = submit_resp.id.take() else {
        if ctx.zdr {
            if let Some(m) = submit_resp.message.as_mut() {
                openproxy_types::zdr::zeroize_string(m);
            }
            if let Some(e) = submit_resp.error.as_mut() {
                openproxy_types::zdr::zeroize_string(e);
            }
            return Err(CoreError::Validation("horde submission failed".into()));
        }
        let msg = submit_resp
            .message
            .or(submit_resp.error)
            .unwrap_or_else(|| "unknown horde submission error".to_string());
        return Err(CoreError::Validation(format!(
            "horde submission failed: {msg}"
        )));
    };
    if job_id.is_empty()
        || job_id.len() > 128
        || !job_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CoreError::Validation(
            "horde submission returned an invalid job id".into(),
        ));
    }

    let base_url = adapter.config().base_url.as_str();
    let check_url = format!("{base_url}/generate/check/{job_id}");
    let status_url = format!("{base_url}/generate/status/{job_id}");

    let auth_headers = crate::unary::ZeroizeGuard::new(
        adapter.build_headers(
            api_key,
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new(""),
        ),
        ctx.zdr,
        crate::unary::zeroize_string_pairs,
    );

    // Con targets fallback no-Horde hace failover a los 45s; si no, espera hasta 120s
    let timeout = if ctx.has_alternatives {
        std::time::Duration::from_secs(45)
    } else {
        std::time::Duration::from_secs(120)
    };
    let start = Instant::now();

    while start.elapsed() < timeout {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;

        let mut req = UpstreamRequest::get(&check_url);
        for (k, v) in auth_headers.iter() {
            if let (Ok(name), Ok(val)) = (
                http::header::HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                req.headers.insert(name, val);
            }
        }

        let resp = upstream_client
            .call(req, TimeoutProfile::Chat, CancellationToken::new())
            .await
            .map_err(|e| {
                if ctx.zdr {
                    CoreError::UpstreamConnection("horde check error".into())
                } else {
                    CoreError::UpstreamConnection(format!("horde check error: {e:?}"))
                }
            })?;

        if resp.status.as_u16() != 200 {
            continue;
        }

        let raw_body = resp.collect_zdr(ctx.zdr).await.map_err(|e| {
            if ctx.zdr {
                CoreError::UpstreamConnection("horde check body error".into())
            } else {
                CoreError::UpstreamConnection(format!("horde check body error: {e:?}"))
            }
        })?;
        let body = crate::unary::ZeroizeGuard::new(raw_body, ctx.zdr, crate::unary::zeroize_bytes);

        let check: HordeCheckResponse = if ctx.zdr {
            serde_json::from_slice(&body)
                .map_err(|_| CoreError::Parse("horde check parse error".into()))?
        } else {
            serde_json::from_slice(&body).ctx_parse("horde check parse error")?
        };

        openproxy_types::emit_stage_event!(
            request_id: ctx.request_id,
            trace_id: ctx.trace_id,
            stage: "waiting_upstream",
            elapsed_ms: ctx.started.elapsed().as_millis() as u64,
            provider_id: "horde",
            status_code: 202,
            endpoint_kind: openproxy_types::EndpointKind::Image,
        );

        if check.faulted == Some(true) {
            cancel_horde_job(upstream_client, base_url, &job_id, &auth_headers).await;
            return Err(CoreError::UpstreamConnection(
                "horde job faulted or worker unavailable".into(),
            ));
        }

        if check.done == Some(true) || check.finished.unwrap_or(0) > 0 {
            break;
        }
    }

    if start.elapsed() >= timeout {
        cancel_horde_job(upstream_client, base_url, &job_id, &auth_headers).await;
        return Err(CoreError::UpstreamTimeout {
            phase: "horde_polling".into(),
            ms: timeout.as_millis() as u64,
        });
    }

    let mut req = UpstreamRequest::get(&status_url);
    for (k, v) in auth_headers.iter() {
        if let (Ok(name), Ok(val)) = (
            http::header::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            req.headers.insert(name, val);
        }
    }

    let resp = upstream_client
        .call(req, TimeoutProfile::Chat, CancellationToken::new())
        .await
        .map_err(|e| {
            if ctx.zdr {
                CoreError::UpstreamConnection("horde status error".into())
            } else {
                CoreError::UpstreamConnection(format!("horde status error: {e:?}"))
            }
        })?;

    let raw_body = resp.collect_zdr(ctx.zdr).await.map_err(|e| {
        if ctx.zdr {
            CoreError::UpstreamConnection("horde status body error".into())
        } else {
            CoreError::UpstreamConnection(format!("horde status body error: {e:?}"))
        }
    })?;
    let body = crate::unary::ZeroizeGuard::new(raw_body, ctx.zdr, crate::unary::zeroize_bytes);

    let status: HordeStatusResponse = if ctx.zdr {
        serde_json::from_slice(&body)
            .map_err(|_| CoreError::Parse("horde status parse error".into()))?
    } else {
        serde_json::from_slice(&body).ctx_parse("horde status parse error")?
    };

    let mut generations = crate::unary::ZeroizeGuard::new(
        std::collections::VecDeque::from(status.generations.unwrap_or_default()),
        ctx.zdr,
        zeroize_horde_generations,
    );
    if generations.is_empty() {
        cancel_horde_job(upstream_client, base_url, &job_id, &auth_headers).await;
        return Err(CoreError::UpstreamConnection(
            "horde returned no generations".into(),
        ));
    }

    let mut data = crate::unary::ZeroizeOnDrop::new(
        Vec::with_capacity(generations.len()),
        ctx.zdr,
        zeroize_image_data_vec,
    );
    let mut detected_format: Option<String> = None;
    while let Some(mut gen_item) = generations.pop_front() {
        if gen_item.censored == Some(true) || gen_item.state.as_deref() == Some("censored") {
            let worker_label = if ctx.zdr {
                None
            } else {
                gen_item.worker_name.take()
            };
            if ctx.zdr {
                zeroize_horde_generation_item(&mut gen_item);
            }
            cancel_horde_job(upstream_client, base_url, &job_id, &auth_headers).await;
            let msg = match worker_label {
                Some(worker) => format!("generation censored by worker {worker}"),
                None => "generation censored by worker".to_string(),
            };
            return Err(CoreError::Validation(msg));
        }
        if gen_item.state.as_deref() == Some("csam") {
            if ctx.zdr {
                zeroize_horde_generation_item(&mut gen_item);
            }
            cancel_horde_job(upstream_client, base_url, &job_id, &auth_headers).await;
            return Err(CoreError::Validation(
                "generation rejected: content safety violation (csam)".into(),
            ));
        }

        let Some(img) = gen_item.img.take() else {
            if ctx.zdr {
                zeroize_horde_generation_item(&mut gen_item);
            }
            continue;
        };
        if ctx.zdr {
            zeroize_horde_generation_item(&mut gen_item);
        }

        if img.starts_with("http://") || img.starts_with("https://") {
            if ctx.response_format == Some("url") {
                if let Some(items) = data.as_mut() {
                    items.push(ImageData {
                        url: Some(img),
                        b64_json: None,
                        revised_prompt: None,
                    });
                }
            } else {
                let img_guard = crate::unary::ZeroizeGuard::new(
                    img,
                    ctx.zdr,
                    openproxy_types::zdr::zeroize_string,
                );
                // Security (OP-22): the `img` URL is supplied by an AI Horde
                // WORKER — anyone can register one. Apply the same guards the
                // server-side image fetch uses: scheme restricted to http(s),
                // ports restricted to 80/443, and every resolved address must
                // be public (the generic connector filter blocks private IPs
                // at dial time, but the port and byte caps are enforced here).
                validate_horde_image_url(&img_guard).await?;
                let dl_bytes = download_horde_image_capped(
                    upstream_client,
                    &img_guard,
                    HORDE_IMAGE_FETCH_LIMIT_BYTES,
                    ctx.zdr,
                )
                .await?;
                let zdr = ctx.zdr;
                let (b64_guard, _mime, ext) = tokio::task::spawn_blocking(move || {
                    let dl_guard =
                        crate::unary::ZeroizeGuard::new(dl_bytes, zdr, crate::unary::zeroize_bytes);
                    finalize_horde_image_bytes(&dl_guard, zdr).map(|(b64, mime, ext)| {
                        let guard = crate::unary::ZeroizeOnDrop::new(
                            b64,
                            zdr,
                            openproxy_types::zdr::zeroize_string as fn(&mut String),
                        );
                        (guard, mime, ext)
                    })
                })
                .await
                .map_err(|e| {
                    if ctx.zdr {
                        CoreError::UpstreamConnection("horde image transcode task failed".into())
                    } else {
                        CoreError::UpstreamConnection(format!(
                            "horde image transcode task failed: {e}"
                        ))
                    }
                })?
                .map_err(|err| {
                    if ctx.zdr {
                        tracing::warn!(
                            request_id = ctx.request_id,
                            job_id = %job_id,
                            "horde worker URL returned invalid image bytes"
                        );
                        CoreError::UpstreamConnection("horde returned malformed image".into())
                    } else {
                        tracing::warn!(
                            request_id = ctx.request_id,
                            job_id = %job_id,
                            error = %err,
                            "horde worker URL returned invalid image bytes"
                        );
                        CoreError::UpstreamConnection(format!(
                            "horde returned malformed image: {err}"
                        ))
                    }
                })?;
                if detected_format.is_none() {
                    detected_format = Some(ext.to_string());
                }
                if let Some(items) = data.as_mut() {
                    items.push(ImageData {
                        url: None,
                        b64_json: Some(b64_guard.take()?),
                        revised_prompt: None,
                    });
                }
            }
        } else {
            let zdr = ctx.zdr;
            let normalized_res = tokio::task::spawn_blocking(move || {
                let img_guard =
                    crate::unary::ZeroizeGuard::new(img, zdr, openproxy_types::zdr::zeroize_string);
                normalize_horde_base64_image_with_zdr(&img_guard, zdr).map(
                    |(clean_b64, mime, ext)| {
                        let guard = crate::unary::ZeroizeOnDrop::new(
                            clean_b64,
                            zdr,
                            openproxy_types::zdr::zeroize_string as fn(&mut String),
                        );
                        (guard, mime, ext)
                    },
                )
            })
            .await
            .map_err(|e| {
                if ctx.zdr {
                    CoreError::UpstreamConnection("horde image normalize task failed".into())
                } else {
                    CoreError::UpstreamConnection(format!("horde image normalize task failed: {e}"))
                }
            })?;
            let (clean_b64_guard, mime, ext) = match normalized_res {
                Ok(normalized) => normalized,
                Err(err) => {
                    if ctx.zdr {
                        tracing::warn!(
                            request_id = ctx.request_id,
                            job_id = %job_id,
                            "horde returned malformed inline base64 image"
                        );
                    } else {
                        tracing::warn!(
                            request_id = ctx.request_id,
                            job_id = %job_id,
                            error = %err,
                            "horde returned malformed inline base64 image"
                        );
                    }
                    cancel_horde_job(upstream_client, base_url, &job_id, &auth_headers).await;
                    if ctx.zdr {
                        return Err(CoreError::UpstreamConnection(
                            "horde returned malformed base64 image".into(),
                        ));
                    }
                    return Err(CoreError::UpstreamConnection(format!(
                        "horde returned malformed base64 image: {err}"
                    )));
                }
            };
            if detected_format.is_none() {
                detected_format = Some(ext.to_string());
            }
            if ctx.response_format == Some("url") {
                let data_url = clean_b64_guard
                    .as_ref()
                    .map(|clean| format!("data:{mime};base64,{clean}"));
                drop(clean_b64_guard);
                if let (Some(items), Some(url)) = (data.as_mut(), data_url) {
                    items.push(ImageData {
                        url: Some(url),
                        b64_json: None,
                        revised_prompt: None,
                    });
                }
            } else if let Some(items) = data.as_mut() {
                items.push(ImageData {
                    url: None,
                    b64_json: Some(clean_b64_guard.take()?),
                    revised_prompt: None,
                });
            }
        }
    }

    if data.as_ref().is_none_or(Vec::is_empty) {
        cancel_horde_job(upstream_client, base_url, &job_id, &auth_headers).await;
        return Err(CoreError::UpstreamConnection(
            "horde returned no valid images".into(),
        ));
    }

    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;

    Ok(ImageGenerationResponse {
        created,
        data: data.take()?.into_boxed_slice(),
        usage: None,
        background: None,
        output_format: detected_format,
        quality: None,
        size: None,
    })
}

fn is_webp_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

fn detect_horde_image_format(bytes: &[u8]) -> (&'static str, &'static str) {
    if is_webp_bytes(bytes) {
        ("image/webp", "webp")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("image/png", "png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        ("image/jpeg", "jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ("image/gif", "gif")
    } else {
        ("image/webp", "webp")
    }
}

fn transcode_webp_to_png(webp_bytes: &[u8], zdr: bool) -> std::result::Result<Vec<u8>, String> {
    let img =
        image::load_from_memory_with_format(webp_bytes, image::ImageFormat::WebP).map_err(|e| {
            if zdr {
                "failed to decode webp image".to_string()
            } else {
                format!("failed to decode webp image: {e}")
            }
        })?;
    let img_guard = crate::unary::ZeroizeGuard::new(Some(img), zdr, zeroize_dynamic_image_opt);
    let mut out = crate::unary::ZeroizeOnDrop::new(
        std::io::Cursor::new(Vec::new()),
        zdr,
        |cursor: &mut std::io::Cursor<Vec<u8>>| {
            openproxy_types::zdr::zeroize_vec_u8(cursor.get_mut());
        },
    );
    if let (Some(img_ref), Some(cursor_mut)) = (img_guard.as_ref(), out.as_mut()) {
        img_ref
            .write_to(cursor_mut, image::ImageFormat::Png)
            .map_err(|e| {
                if zdr {
                    "failed to encode png image".to_string()
                } else {
                    format!("failed to encode png image: {e}")
                }
            })?;
    }
    out.take()
        .map(std::io::Cursor::into_inner)
        .map_err(|_| "failed to finalize png buffer".to_string())
}

fn finalize_horde_image_bytes(
    decoded: &[u8],
    zdr: bool,
) -> std::result::Result<(String, &'static str, &'static str), String> {
    use base64::Engine as _;

    if decoded.is_empty() {
        return Err("empty decoded image payload".to_string());
    }
    if is_webp_bytes(decoded) {
        let png_bytes = crate::unary::ZeroizeGuard::new(
            transcode_webp_to_png(decoded, zdr)?,
            zdr,
            openproxy_types::zdr::zeroize_vec_u8,
        );
        let canonical_b64 = base64::engine::general_purpose::STANDARD.encode(&*png_bytes);
        return Ok((canonical_b64, "image/png", "png"));
    }
    let (mime, ext) = detect_horde_image_format(decoded);
    let canonical_b64 = base64::engine::general_purpose::STANDARD.encode(decoded);
    Ok((canonical_b64, mime, ext))
}

/// Normalizes an inline base64 image string returned by AI Horde:
/// strips optional `data:...;base64,` prefixes and embedded whitespace,
/// decodes with standard (or unpadded) base64, sniffs real magic bytes,
/// transcodes WebP (`RIFF....WEBP`) to PNG for OpenAI/Telegram compatibility,
/// and re-encodes to canonical padded `STANDARD` base64.
///
/// Returns `(canonical_b64, mime_type, format_ext)`.
#[cfg(test)]
pub(crate) fn normalize_horde_base64_image(
    raw: &str,
) -> std::result::Result<(String, &'static str, &'static str), String> {
    normalize_horde_base64_image_with_zdr(raw, false)
}

pub(crate) fn normalize_horde_base64_image_with_zdr(
    raw: &str,
    zdr: bool,
) -> std::result::Result<(String, &'static str, &'static str), String> {
    use base64::Engine as _;
    use std::borrow::Cow;

    let trimmed = raw.trim();
    let payload = if trimmed.starts_with("data:") {
        let Some((_, rest)) = trimmed.split_once(";base64,") else {
            return Err("malformed data URI without ';base64,' marker".to_string());
        };
        rest.trim()
    } else {
        trimmed
    };

    let clean = crate::unary::ZeroizeGuard::new(
        if payload
            .bytes()
            .any(|b| matches!(b, b'\r' | b'\n' | b' ' | b'\t'))
        {
            Cow::Owned(
                payload
                    .chars()
                    .filter(|c| !matches!(c, '\r' | '\n' | ' ' | '\t'))
                    .collect(),
            )
        } else {
            Cow::Borrowed(payload)
        },
        zdr,
        |c: &mut Cow<'_, str>| {
            if let Cow::Owned(s) = c {
                openproxy_types::zdr::zeroize_string(s);
            }
        },
    );

    if clean.is_empty() {
        return Err("empty base64 image payload".to_string());
    }

    let decoded = crate::unary::ZeroizeGuard::new(
        base64::engine::general_purpose::STANDARD
            .decode(clean.as_bytes())
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(clean.as_bytes()))
            .map_err(|e| format!("invalid base64 image payload: {e}"))?,
        zdr,
        openproxy_types::zdr::zeroize_vec_u8,
    );

    finalize_horde_image_bytes(&decoded, zdr)
}

/// Hard cap on a worker-supplied Horde image download (OP-22).
const HORDE_IMAGE_FETCH_LIMIT_BYTES: usize = 20 * 1024 * 1024;

/// Validate a worker-supplied `img` URL before the gateway fetches it (OP-22).
///
/// Mirrors the guards of the server-side `fetch_remote_image`: http(s) scheme
/// only, standard ports only, and every resolved address must be public —
/// previously ANY port was reachable and the response was collected into RAM
/// without a byte cap.
async fn validate_horde_image_url(url: &str) -> Result<()> {
    let uri: http::Uri = url
        .parse()
        .map_err(|e| CoreError::Validation(format!("invalid worker image URL: {e}")))?;

    let scheme = uri.scheme_str();
    if scheme != Some("http") && scheme != Some("https") {
        return Err(CoreError::Validation(
            "worker image URL must use http or https".into(),
        ));
    }

    let host = uri
        .host()
        .ok_or_else(|| CoreError::Validation("worker image URL must have a host".into()))?;

    let port = uri
        .port_u16()
        .unwrap_or(if scheme == Some("https") { 443 } else { 80 });
    if port != 80 && port != 443 {
        return Err(CoreError::Validation(
            "worker image URL rejected: non-standard ports are not allowed".into(),
        ));
    }

    let allow_private = cfg!(test)
        || std::env::var("OPENPROXY_ALLOW_PRIVATE_IMAGES").is_ok_and(|v| v == "true" || v == "1");
    if !allow_private {
        openproxy_adapters::upstream::resolve_public_host(host, port)
            .await
            .map_err(|e| CoreError::Validation(format!("worker image URL host rejected: {e}")))?;
    }
    Ok(())
}

/// Bounded download of a worker-supplied image (OP-22): aborts as soon as the
/// cap is exceeded instead of accumulating the whole response in RAM.
async fn download_horde_image_capped(
    upstream_client: &Arc<openproxy_adapters::UpstreamClient>,
    url: &str,
    limit_bytes: usize,
    zdr: bool,
) -> Result<bytes::Bytes> {
    let mut req = UpstreamRequest::get(url);
    req.is_streaming = false;
    let profile = TimeoutProfile::Custom(openproxy_adapters::ResolvedTimeouts {
        dns_ms: 5_000,
        dial_ms: 5_000,
        tls_ms: 5_000,
        write_ms: 5_000,
        headers_ms: 10_000,
        body_chunk_ms: 15_000,
        total_ms: 60_000,
    });
    let mut resp = upstream_client
        .call(req, profile, CancellationToken::new())
        .await
        .map_err(|e| {
            if zdr {
                CoreError::UpstreamConnection("download image error".into())
            } else {
                CoreError::UpstreamConnection(format!("download image error: {e:?}"))
            }
        })?;

    if !resp.status.is_success() {
        return Err(CoreError::UpstreamConnection(format!(
            "worker image URL returned HTTP {} (expected 2xx)",
            resp.status
        )));
    }

    let mut buf = crate::unary::ZeroizeOnDrop::new(
        bytes::BytesMut::new(),
        zdr,
        openproxy_types::zdr::zeroize_bytes_mut,
    );
    loop {
        let Some(mut chunk) = resp.body.next_chunk().await.map_err(|e| {
            if zdr {
                CoreError::UpstreamConnection("download image body error".into())
            } else {
                CoreError::UpstreamConnection(format!("download image body error: {e:?}"))
            }
        })?
        else {
            break;
        };
        let current_len = buf.as_ref().map_or(0, bytes::BytesMut::len);
        if current_len + chunk.len() > limit_bytes {
            if zdr {
                crate::unary::zeroize_bytes(&mut chunk);
            }
            return Err(CoreError::Validation(format!(
                "worker image exceeds the {} MiB fetch limit",
                limit_bytes / (1024 * 1024)
            )));
        }
        if let Some(buf_mut) = buf.as_mut() {
            buf_mut.extend_from_slice(&chunk);
        }
        if zdr {
            crate::unary::zeroize_bytes(&mut chunk);
        }
        resp.body.note_content_chunk();
    }
    Ok(buf.take()?.freeze())
}

#[cfg(test)]
#[path = "../../tests/unit/images__horde_poll__wave4_job_id_validation_tests.rs"]
mod wave4_job_id_validation_tests;
