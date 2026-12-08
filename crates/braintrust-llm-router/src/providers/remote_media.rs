use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use lingua::processing::{adapter_for_format, adapters, normalize_universal_request_for_target};
use lingua::providers::google::generated::Part;
use lingua::providers::openai::generated::{
    ContentInputItemContentList, File, HilariousType, InputAudio, InputAudioFormat,
    PurpleContentPart, PurpleType,
};
use lingua::universal::message::{AudioFormat, Message, UserContent, UserContentPart};
use lingua::util::media::{
    FileMetadata, MediaBlock, infer_mime_type_from_reference, media_block_to_url,
    parse_base64_data_url, parse_file_metadata_from_url,
};
use lingua::{ProviderFormat, TransformError};

use crate::catalog::ModelSpec;
use crate::error::{Error, Result};

use super::body_model::rewrite_body_model_if_required;
use super::json_selection::{
    Segment::{Each, Key},
    select,
};

const MAX_REMOTE_MEDIA_BYTES: usize = 5 * 1024 * 1024;
const MAX_REMOTE_PDF_BYTES: usize = 20 * 1024 * 1024;
const MAX_REMOTE_AUDIO_BYTES: usize = 20 * 1024 * 1024;
// Google only: an hour of 128 kbps MP3 is 55 MiB. Base64 makes 64 MiB about 89.5 MB, under
// the Gemini Developer API's 100 MB inline limit; Vertex allows 256 MB per inline part.
const MAX_REMOTE_GOOGLE_AUDIO_BYTES: usize = 64 * 1024 * 1024;

fn remote_media_limits(
    url: &str,
    declared_mime_type: Option<&str>,
    policy: RemoteMediaPolicy,
) -> (Option<&'static [&'static str]>, usize) {
    let inferred_mime_type = if declared_mime_type.is_none() {
        infer_mime_type_from_reference(None, Some(url))
    } else {
        None
    };
    if declared_mime_type
        .or(inferred_mime_type.as_deref())
        .is_some_and(|mime| {
            matches!(
                normalized_media_type(mime).as_str(),
                "audio/wav" | "audio/mpeg" | "audio/ogg"
            )
        })
    {
        return (
            Some(&[
                "audio/wav",
                "audio/x-wav",
                "video/audio/wav",
                "audio/mpeg",
                "audio/mp3",
                "audio/ogg",
            ]),
            policy.max_audio_bytes,
        );
    }
    if pdf_url_metadata(url).is_some() {
        return (Some(&["application/pdf"]), MAX_REMOTE_PDF_BYTES);
    }
    (None, MAX_REMOTE_MEDIA_BYTES)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RemoteMediaPolicy {
    pub(crate) inline_images: bool,
    pub(crate) inline_files: bool,
    pub(crate) inline_audio: bool,
    /// Download cap per recognized audio attachment (wav, mpeg, ogg).
    pub(crate) max_audio_bytes: usize,
}

impl RemoteMediaPolicy {
    pub(crate) const GOOGLE: Self = Self {
        inline_images: true,
        inline_files: true,
        inline_audio: true,
        max_audio_bytes: MAX_REMOTE_GOOGLE_AUDIO_BYTES,
    };

    pub(crate) const BEDROCK: Self = Self {
        inline_images: true,
        inline_files: false,
        inline_audio: false,
        max_audio_bytes: MAX_REMOTE_AUDIO_BYTES,
    };

    pub(crate) const OPENAI: Self = Self {
        inline_images: false,
        inline_files: false,
        inline_audio: true,
        max_audio_bytes: MAX_REMOTE_AUDIO_BYTES,
    };

    pub(crate) const NONE: Self = Self {
        inline_images: false,
        inline_files: false,
        inline_audio: false,
        max_audio_bytes: MAX_REMOTE_AUDIO_BYTES,
    };

    pub(crate) fn for_format(format: ProviderFormat) -> Option<Self> {
        match format {
            ProviderFormat::Google => Some(Self::GOOGLE),
            ProviderFormat::BedrockAnthropic | ProviderFormat::Converse => Some(Self::BEDROCK),
            ProviderFormat::ChatCompletions => Some(Self::OPENAI),
            ProviderFormat::Anthropic
            | ProviderFormat::VertexAnthropic
            | ProviderFormat::Responses => Some(Self::NONE),
            _ => None,
        }
    }
}

type FetchMediaFuture<'a> = Pin<Box<dyn Future<Output = Result<MediaBlock>> + Send + 'a>>;

fn pdf_url_metadata(url: &str) -> Option<FileMetadata> {
    if !is_remote_media_url(url) {
        return None;
    }
    parse_file_metadata_from_url(url).filter(|metadata| {
        metadata.filename.to_ascii_lowercase().ends_with(".pdf")
            || metadata
                .content_type
                .as_deref()
                .is_some_and(|mime| normalized_media_type(mime) == "application/pdf")
    })
}

async fn normalize_pdf_images<F>(
    body: Bytes,
    target_format: ProviderFormat,
    fetch: &mut F,
) -> Result<Bytes>
where
    F: for<'a> FnMut(&'a str, Option<&'a str>) -> FetchMediaFuture<'a>,
{
    let mut replacements = Vec::new();
    for (pointer, part) in
        select::<PurpleContentPart>(&body, &[Key("messages"), Each, Key("content"), Each])?
    {
        if part.content_part_type != PurpleType::ImageUrl {
            continue;
        }
        let Some(image) = part.image_url else {
            continue;
        };
        let (filename, mut media) = if let Some(media) = parse_base64_data_url(&image.url) {
            if normalized_media_type(&media.media_type) != "application/pdf" {
                continue;
            }
            ("file.pdf".to_string(), media)
        } else if let Some(metadata) = pdf_url_metadata(&image.url) {
            let media = fetch(&image.url, None).await?;
            if normalized_media_type(&media.media_type) != "application/pdf" {
                return Err(Error::InvalidRequest(
                    "PDF attachment URL did not return application/pdf".into(),
                ));
            }
            (metadata.filename, media)
        } else {
            continue;
        };
        media.media_type = "application/pdf".into();
        // image_url has no filename. Anthropic documents cannot represent an
        // inferred filename, so do not introduce one during normalization.
        let filename = match target_format {
            ProviderFormat::Anthropic
            | ProviderFormat::BedrockAnthropic
            | ProviderFormat::VertexAnthropic => None,
            _ => Some(filename),
        };
        replacements.push((
            pointer,
            File {
                filename,
                file_data: Some(media_block_to_url(&media)),
                file_id: None,
            },
        ));
    }
    if replacements.is_empty() {
        return Ok(body);
    }
    let mut payload: lingua::serde_json::Value = lingua::serde_json::from_slice(&body)?;
    for (pointer, file) in replacements {
        let part = payload
            .pointer_mut(&pointer)
            .and_then(|part| part.as_object_mut())
            .ok_or_else(|| Error::InvalidRequest("selected PDF part is missing".into()))?;
        part.remove("image_url");
        part.insert(
            "type".into(),
            lingua::serde_json::to_value(PurpleType::File)?,
        );
        part.insert("file".into(), lingua::serde_json::to_value(file)?);
    }
    Ok(Bytes::from(lingua::serde_json::to_vec(&payload)?))
}

// An internal fetch operation, not a provider wire format. Paths are obtained while
// deserializing generated content parts; only the selected data string is replaced.
struct RemoteAudio {
    pointer: String,
    url: String,
    mime_type: String,
}

fn openai_audio(pointer: String, audio: InputAudio) -> Option<RemoteAudio> {
    is_remote_media_url(&audio.data).then(|| RemoteAudio {
        pointer: format!("{pointer}/input_audio/data"),
        url: audio.data,
        mime_type: match audio.format {
            InputAudioFormat::Mp3 => "audio/mpeg",
            InputAudioFormat::Wav => "audio/wav",
        }
        .into(),
    })
}

fn remote_audio(body: &[u8], format: ProviderFormat) -> Result<Vec<RemoteAudio>> {
    let mut audio = Vec::new();
    match format {
        ProviderFormat::ChatCompletions => {
            for (pointer, part) in
                select::<PurpleContentPart>(body, &[Key("messages"), Each, Key("content"), Each])?
            {
                if part.content_part_type == PurpleType::InputAudio
                    && let Some(remote) = part
                        .input_audio
                        .and_then(|input| openai_audio(pointer, input))
                {
                    audio.push(remote);
                }
            }
        }
        ProviderFormat::Responses => {
            for (pointer, part) in select::<ContentInputItemContentList>(
                body,
                &[Key("input"), Each, Key("content"), Each],
            )? {
                if part.input_content_type == HilariousType::InputAudio
                    && let Some(remote) = part
                        .input_audio
                        .and_then(|input| openai_audio(pointer, input))
                {
                    audio.push(remote);
                }
            }
        }
        ProviderFormat::Google => {
            for (pointer, part) in
                select::<Part>(body, &[Key("contents"), Each, Key("parts"), Each])?
            {
                if let Some(blob) = part.inline_data
                    && let Some(url) = blob.data.filter(|data| is_remote_media_url(data))
                {
                    let mime_type = blob.mime_type.ok_or_else(|| {
                        Error::InvalidRequest("remote inlineData requires mimeType".into())
                    })?;
                    audio.push(RemoteAudio {
                        pointer: format!("{pointer}/inlineData/data"),
                        url,
                        mime_type,
                    });
                }
            }
        }
        _ => {}
    }
    Ok(audio)
}

pub(crate) fn reject_remote_responses_audio(body: &[u8]) -> Result<()> {
    if !remote_audio(body, ProviderFormat::Responses)?.is_empty() {
        return Err(Error::InvalidRequest(
            "Responses input_audio.data requires base64 audio; remote audio URLs are not supported"
                .into(),
        ));
    }
    Ok(())
}

async fn inline_native_audio<F>(
    body: Bytes,
    audio: Vec<RemoteAudio>,
    fetch: &mut F,
) -> Result<Bytes>
where
    F: for<'a> FnMut(&'a str, Option<&'a str>) -> FetchMediaFuture<'a>,
{
    let mut payload: lingua::serde_json::Value = lingua::serde_json::from_slice(&body)?;
    for remote in audio {
        let media = fetch(&remote.url, Some(&remote.mime_type)).await?;
        if normalized_media_type(&remote.mime_type) != normalized_media_type(&media.media_type) {
            return Err(Error::InvalidRequest(format!(
                "remote audio MIME type {} does not match declared MIME type {}",
                media.media_type, remote.mime_type
            )));
        }
        // Mechanical write to a path already validated by a generated type. Never
        // reserialize that type: it does not retain every provider extension.
        let data = payload.pointer_mut(&remote.pointer).ok_or_else(|| {
            Error::InvalidRequest("selected audio data is missing from the original payload".into())
        })?;
        *data = lingua::serde_json::Value::String(media.data);
    }
    Ok(Bytes::from(lingua::serde_json::to_vec(&payload)?))
}

#[derive(Debug)]
pub(crate) struct PreparedRemoteMediaRequest {
    pub(crate) bytes: Bytes,
    pub(crate) detected_format: Option<ProviderFormat>,
    pub(crate) requires_json_response: bool,
    pub(crate) lingua_passthrough: bool,
}

pub(crate) async fn prepare_request_with_remote_media(
    body: Bytes,
    spec: &ModelSpec,
    format: ProviderFormat,
    policy: RemoteMediaPolicy,
    rewrite_body_model: bool,
    additional_ca_bundle: Option<&str>,
) -> Result<PreparedRemoteMediaRequest> {
    let additional_ca_bundle = additional_ca_bundle.map(Arc::<str>::from);
    prepare_request_with_remote_media_and_fetch_with_model_rewrite(
        body,
        spec,
        format,
        policy,
        rewrite_body_model,
        move |url, declared_mime_type| {
            let additional_ca_bundle = additional_ca_bundle.clone();
            Box::pin(async move {
                fetch_remote_media_as_base64(
                    url,
                    declared_mime_type,
                    policy,
                    additional_ca_bundle.as_deref(),
                )
                .await
            })
        },
    )
    .await
}

async fn fetch_remote_media_as_base64(
    url: &str,
    declared_mime_type: Option<&str>,
    policy: RemoteMediaPolicy,
    additional_ca_bundle: Option<&str>,
) -> Result<MediaBlock> {
    let (allowed_types, max_bytes) = remote_media_limits(url, declared_mime_type, policy);
    lingua::util::media::convert_media_to_base64_with_additional_ca_bundle(
        url,
        allowed_types,
        Some(max_bytes),
        additional_ca_bundle,
    )
    .await
    .map_err(|e| Error::InvalidRequest(format!("failed to fetch media URL: {e}")))
}

#[cfg(test)]
pub(crate) async fn prepare_request_with_remote_media_and_fetch<F>(
    body: Bytes,
    spec: &ModelSpec,
    format: ProviderFormat,
    policy: RemoteMediaPolicy,
    mut fetch: F,
) -> Result<PreparedRemoteMediaRequest>
where
    F: for<'a> FnMut(&'a str) -> FetchMediaFuture<'a>,
{
    prepare_request_with_remote_media_and_fetch_with_model_rewrite(
        body,
        spec,
        format,
        policy,
        true,
        |url, _declared_mime_type| fetch(url),
    )
    .await
}

async fn prepare_request_with_remote_media_and_fetch_with_model_rewrite<F>(
    body: Bytes,
    spec: &ModelSpec,
    format: ProviderFormat,
    policy: RemoteMediaPolicy,
    rewrite_body_model: bool,
    mut fetch: F,
) -> Result<PreparedRemoteMediaRequest>
where
    F: for<'a> FnMut(&'a str, Option<&'a str>) -> FetchMediaFuture<'a>,
{
    let parsed = lingua::parse_json_body(body)?;
    let source_adapter = adapters()
        .iter()
        .map(|adapter| adapter.as_ref())
        .find(|adapter| adapter.detect_request(&parsed.value))
        .ok_or(TransformError::UnableToDetectRequestFormat)?;
    let normalized_body = if source_adapter.format() == ProviderFormat::ChatCompletions {
        normalize_pdf_images(parsed.bytes.clone(), format, &mut fetch).await?
    } else {
        parsed.bytes.clone()
    };
    let pdf_normalized = normalized_body != parsed.bytes;
    let parsed = if pdf_normalized {
        lingua::parse_json_body(normalized_body)?
    } else {
        parsed
    };
    let payload = parsed.value;
    let body = parsed.bytes;
    if source_adapter.format() == ProviderFormat::Responses {
        reject_remote_responses_audio(&body)?;
    }
    let requires_json_response = source_adapter
        .request_requires_json_response(&payload)
        .map_err(Error::from)?;
    let audio = remote_audio(&body, source_adapter.format())?;
    let has_remote_audio = !audio.is_empty();

    if has_remote_audio && !policy.inline_audio {
        return Err(Error::InvalidRequest(format!(
            "remote audio input is unsupported for {format:?}"
        )));
    }

    if source_adapter.format() == format && !has_remote_audio {
        return Ok(PreparedRemoteMediaRequest {
            bytes: if rewrite_body_model {
                rewrite_body_model_if_required(body, format, &spec.model)
            } else {
                body
            },
            detected_format: None,
            requires_json_response,
            lingua_passthrough: !pdf_normalized,
        });
    }

    let payload = if has_remote_audio
        && matches!(
            source_adapter.format(),
            ProviderFormat::ChatCompletions | ProviderFormat::Google
        ) {
        let bytes = inline_native_audio(body, audio, &mut fetch).await?;
        if source_adapter.format() == format {
            return Ok(PreparedRemoteMediaRequest {
                bytes: if rewrite_body_model {
                    rewrite_body_model_if_required(bytes, format, &spec.model)
                } else {
                    bytes
                },
                detected_format: None,
                requires_json_response,
                lingua_passthrough: false,
            });
        }
        lingua::parse_json_body(bytes)?.value
    } else {
        payload
    };

    let mut request = source_adapter.request_to_universal(payload)?;
    if rewrite_body_model {
        request.model = Some(spec.model.clone());
    }
    let bytes = prepare_universal_remote_media_request(request, format, policy, &mut fetch).await?;

    Ok(PreparedRemoteMediaRequest {
        bytes,
        detected_format: Some(source_adapter.format()),
        requires_json_response,
        lingua_passthrough: false,
    })
}

async fn prepare_universal_remote_media_request<F>(
    mut request: lingua::UniversalRequest,
    format: ProviderFormat,
    policy: RemoteMediaPolicy,
    fetch: &mut F,
) -> Result<Bytes>
where
    F: for<'a> FnMut(&'a str, Option<&'a str>) -> FetchMediaFuture<'a>,
{
    normalize_universal_request_for_target(&mut request, format);
    inline_remote_media_with_fetch(&mut request, policy, fetch).await?;
    let target_adapter =
        adapter_for_format(format).ok_or(TransformError::UnsupportedTargetFormat(format))?;
    target_adapter.apply_defaults(&mut request);
    lingua::serde_json::to_vec(&target_adapter.request_from_universal(&request)?)
        .map(Bytes::from)
        .map_err(Error::LinguaJson)
}

pub(crate) async fn inline_remote_media_with_fetch<F>(
    request: &mut lingua::UniversalRequest,
    policy: RemoteMediaPolicy,
    mut fetch: F,
) -> Result<()>
where
    F: for<'a> FnMut(&'a str, Option<&'a str>) -> FetchMediaFuture<'a>,
{
    for message in &mut request.messages {
        let content = match message {
            Message::System { content }
            | Message::Developer { content }
            | Message::User { content } => content,
            Message::Assistant { .. } | Message::Tool { .. } | Message::AdditionalTools { .. } => {
                continue;
            }
        };
        let UserContent::Array(parts) = content else {
            continue;
        };

        for part in parts {
            match part {
                UserContentPart::Image {
                    image, media_type, ..
                } if policy.inline_images => {
                    let Some(url) = image.as_str().map(str::to_string) else {
                        continue;
                    };
                    if !is_remote_media_url(&url) {
                        continue;
                    }
                    let media_block = fetch(&url, None).await?;
                    *image = lingua::serde_json::Value::String(media_block.data);
                    *media_type = Some(media_block.media_type);
                }
                UserContentPart::File {
                    data, media_type, ..
                } if policy.inline_files => {
                    let Some(url) = data.as_str().map(str::to_string) else {
                        continue;
                    };
                    if !is_remote_media_url(&url) {
                        continue;
                    }
                    let media_block = fetch(&url, None).await?;
                    *data = lingua::serde_json::Value::String(media_block.data);
                    *media_type = media_block.media_type;
                }
                UserContentPart::Audio { data, format } if policy.inline_audio => {
                    let url = data.clone();
                    if !is_remote_media_url(&url) {
                        continue;
                    }
                    let media_block = fetch(&url, Some(audio_mime_type(format))).await?;
                    if !audio_format_matches_media_type(format, &media_block.media_type) {
                        return Err(Error::InvalidRequest(format!(
                            "remote audio MIME type {} does not match input_audio format {format:?}",
                            media_block.media_type
                        )));
                    }
                    *data = media_block.data;
                }
                UserContentPart::Image { .. }
                | UserContentPart::File { .. }
                | UserContentPart::Audio { .. }
                | UserContentPart::Text(_) => {}
            }
        }
    }

    Ok(())
}

fn audio_mime_type(format: &AudioFormat) -> &'static str {
    match format {
        AudioFormat::Mp3 => "audio/mpeg",
        AudioFormat::Wav => "audio/wav",
    }
}

fn audio_format_matches_media_type(format: &AudioFormat, media_type: &str) -> bool {
    normalized_media_type(media_type) == audio_mime_type(format)
}

fn normalized_media_type(media_type: &str) -> String {
    let media_type = media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase();
    match media_type.as_str() {
        "audio/mp3" => "audio/mpeg".into(),
        "audio/x-wav" | "video/audio/wav" => "audio/wav".into(),
        _ => media_type,
    }
}

fn is_remote_media_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ModelFlavor;
    use lingua::serde_json::json;

    fn spec(model: &str, format: ProviderFormat) -> ModelSpec {
        ModelSpec {
            model: model.to_string(),
            format,
            flavor: ModelFlavor::Chat,
            display_name: None,
            parent: None,
            input_cost_per_mil_tokens: None,
            output_cost_per_mil_tokens: None,
            input_cache_read_cost_per_mil_tokens: None,
            input_cache_write_cost_per_mil_tokens: None,
            input_cache_write_5m_cost_per_mil_tokens: None,
            input_cache_write_1h_cost_per_mil_tokens: None,
            pricing: None,
            multimodal: None,
            reasoning: None,
            max_input_tokens: None,
            max_output_tokens: None,
            supports_streaming: true,
            extra: Default::default(),
            available_providers: Default::default(),
            retired: None,
            providers: None,
        }
    }

    fn google_spec(model: &str) -> ModelSpec {
        spec(model, ProviderFormat::Google)
    }

    fn openai_spec(model: &str) -> ModelSpec {
        spec(model, ProviderFormat::ChatCompletions)
    }

    #[test]
    fn audio_attachment_downloads_allow_full_recordings_without_expanding_image_limits() {
        for url in [
            "https://example.com/conversation.wav",
            "https://example.com/conversation.mp3",
            "https://example.com/opaque-key?X-Amz-Expires=3600&response-content-type=audio%2Fwav",
            "https://example.com/opaque-key?X-Amz-Expires=3600&response-content-disposition=attachment%3B%20filename%3D%22conversation.wav%22",
        ] {
            let (allowed, limit) = remote_media_limits(url, None, RemoteMediaPolicy::OPENAI);
            assert!(allowed.unwrap().contains(&"audio/wav"));
            assert!(limit >= 120 * 24_000 * 2 * 2 + 44);
            assert_eq!(limit, 20 * 1024 * 1024);
        }
        for url in [
            "https://example.com/conversation.ogg",
            "https://example.com/opaque-key?X-Amz-Expires=3600&response-content-type=audio%2Fogg",
        ] {
            let (allowed, limit) = remote_media_limits(url, None, RemoteMediaPolicy::OPENAI);
            assert!(allowed.unwrap().contains(&"audio/ogg"));
            assert_eq!(limit, 20 * 1024 * 1024);
        }
        for url in [
            "https://example.com/image.png",
            "https://example.com/opaque-key",
        ] {
            assert_eq!(
                remote_media_limits(url, None, RemoteMediaPolicy::OPENAI),
                (None, 5 * 1024 * 1024)
            );
        }
        assert_eq!(
            remote_media_limits(
                "https://example.com/file.pdf",
                None,
                RemoteMediaPolicy::OPENAI
            ),
            (Some(&["application/pdf"][..]), 20 * 1024 * 1024)
        );
    }

    #[test]
    fn only_google_audio_gets_the_larger_download_limit() {
        let google = RemoteMediaPolicy::GOOGLE;
        let limit = |url, declared, policy| remote_media_limits(url, declared, policy).1;
        assert_eq!(
            limit("https://example.com/call.mp3", None, google),
            64 * 1024 * 1024
        );
        assert_eq!(
            limit("https://example.com/key", Some("audio/mpeg"), google),
            64 * 1024 * 1024
        );
        assert_eq!(
            limit(
                "https://example.com/call.mp3",
                None,
                RemoteMediaPolicy::OPENAI
            ),
            20 * 1024 * 1024
        );
        assert_eq!(
            limit("https://example.com/image.png", None, google),
            5 * 1024 * 1024
        );
        assert_eq!(
            limit("https://example.com/key", Some("video/mp4"), google),
            5 * 1024 * 1024
        );
        assert_eq!(
            limit("https://example.com/file.pdf", None, google),
            20 * 1024 * 1024
        );
    }

    struct LoopbackMediaFetch {
        previous: Option<std::ffi::OsString>,
    }

    impl LoopbackMediaFetch {
        fn allow() -> Self {
            let previous = std::env::var_os("BRAINTRUST_URL_SECURITY_ALLOW_CIDRS");
            unsafe { std::env::set_var("BRAINTRUST_URL_SECURITY_ALLOW_CIDRS", "127.0.0.1/32") };
            Self { previous }
        }
    }

    impl Drop for LoopbackMediaFetch {
        fn drop(&mut self) {
            match &self.previous {
                Some(previous) => {
                    unsafe { std::env::set_var("BRAINTRUST_URL_SECURITY_ALLOW_CIDRS", previous) };
                }
                None => unsafe { std::env::remove_var("BRAINTRUST_URL_SECURITY_ALLOW_CIDRS") },
            }
        }
    }

    fn audio_request(format: ProviderFormat, mime_type: &str, data: &str) -> Bytes {
        let payload = match format {
            ProviderFormat::Google => json!({
                "contents": [{"role": "user", "parts": [{
                    "inlineData": {"mimeType": mime_type, "data": data}
                }]}]
            }),
            ProviderFormat::ChatCompletions => json!({
                "model": "test-model",
                "messages": [{"role": "user", "content": [{
                    "type": "input_audio",
                    "input_audio": {
                        "format": if mime_type == "audio/mpeg" { "mp3" } else { "wav" },
                        "data": data
                    }
                }]}]
            }),
            _ => panic!("unsupported test format"),
        };
        Bytes::from(lingua::serde_json::to_vec(&payload).unwrap())
    }

    #[tokio::test]
    #[serial_test::serial(remote_media_fetch)]
    async fn google_wav_alias_downloads_small_and_full_recordings() {
        use base64::Engine;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _loopback = LoopbackMediaFetch::allow();
        let server = MockServer::start().await;
        for size in [16, MAX_REMOTE_MEDIA_BYTES + 1] {
            let data = vec![42; size];
            let endpoint = format!("/{size}.wav");
            Mock::given(method("GET"))
                .and(path(&endpoint))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_bytes(data.clone())
                        .insert_header("Content-Type", "video/audio/wav"),
                )
                .expect(1)
                .mount(&server)
                .await;
            let url = format!("{}{endpoint}", server.uri());
            let prepared = prepare_request_with_remote_media(
                audio_request(ProviderFormat::Google, "video/audio/wav", &url),
                &google_spec("test-model"),
                ProviderFormat::Google,
                RemoteMediaPolicy::GOOGLE,
                true,
                None,
            )
            .await
            .expect("Google's supported WAV MIME alias should pass download validation");
            assert_eq!(
                prepared.bytes,
                audio_request(
                    ProviderFormat::Google,
                    "video/audio/wav",
                    &base64::engine::general_purpose::STANDARD.encode(data),
                )
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial(remote_media_fetch)]
    async fn chat_audio_over_20_mib_downloads_only_for_google_targets() {
        use base64::Engine;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _loopback = LoopbackMediaFetch::allow();
        let server = MockServer::start().await;
        let data = vec![42; 20 * 1024 * 1024 + 1];
        Mock::given(method("GET"))
            .and(path("/call.mp3"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(data.clone(), "audio/mpeg"))
            .mount(&server)
            .await;
        let url = format!("{}/call.mp3", server.uri());
        let prepare = |format| {
            let body = audio_request(ProviderFormat::ChatCompletions, "audio/mpeg", &url);
            async move {
                prepare_request_with_remote_media(
                    body,
                    &spec("test-model", format),
                    format,
                    RemoteMediaPolicy::for_format(format).unwrap(),
                    true,
                    None,
                )
                .await
            }
        };

        let prepared = prepare(ProviderFormat::Google)
            .await
            .expect("a Google target should accept audio over 20 MiB");
        let request: lingua::providers::google::GenerateContentRequest =
            lingua::serde_json::from_slice(&prepared.bytes).expect("google request");
        let parts = request.contents.as_ref().expect("contents")[0]
            .parts
            .as_ref()
            .expect("parts");
        let inline_data = parts[0].inline_data.as_ref().expect("inlineData");
        assert_eq!(inline_data.mime_type.as_deref(), Some("audio/mpeg"));
        assert_eq!(
            inline_data.data.as_deref(),
            Some(
                base64::engine::general_purpose::STANDARD
                    .encode(&data)
                    .as_str()
            )
        );

        let error = prepare(ProviderFormat::ChatCompletions)
            .await
            .expect_err("other targets keep the 20 MiB audio limit");
        assert!(error.to_string().contains("20 MB limit"), "{error}");
    }

    #[tokio::test]
    #[serial_test::serial(remote_media_fetch)]
    async fn declared_audio_downloads_full_recordings_from_opaque_urls() {
        use base64::Engine;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _loopback = LoopbackMediaFetch::allow();
        let server = MockServer::start().await;
        let data = vec![42; MAX_REMOTE_MEDIA_BYTES + 1];
        let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
        for (index, (format, mime_type)) in [
            (ProviderFormat::ChatCompletions, "audio/wav"),
            (ProviderFormat::ChatCompletions, "audio/mpeg"),
            (ProviderFormat::Google, "audio/wav"),
            (ProviderFormat::Google, "audio/mpeg"),
        ]
        .into_iter()
        .enumerate()
        {
            let endpoint = format!("/asset/{index}");
            Mock::given(method("GET"))
                .and(path(&endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_raw(data.clone(), mime_type))
                .expect(1)
                .mount(&server)
                .await;
            let url = format!("{}{endpoint}", server.uri());
            let prepared = prepare_request_with_remote_media(
                audio_request(format, mime_type, &url),
                &spec("test-model", format),
                format,
                RemoteMediaPolicy::for_format(format).unwrap(),
                true,
                None,
            )
            .await
            .expect("declared audio should receive the larger limit without URL metadata");
            assert_eq!(prepared.bytes, audio_request(format, mime_type, &encoded));
        }
    }

    #[tokio::test]
    #[serial_test::serial(remote_media_fetch)]
    async fn audio_downloads_enforce_size_and_mime_limits() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _loopback = LoopbackMediaFetch::allow();
        let server = MockServer::start().await;
        for (endpoint, mime_type, size, declared, expected_error) in [
            (
                "/image.png",
                "image/png",
                MAX_REMOTE_MEDIA_BYTES + 1,
                None,
                Some("5 MB limit"),
            ),
            (
                "/file.pdf",
                "application/pdf",
                MAX_REMOTE_MEDIA_BYTES + 1,
                None,
                None,
            ),
            (
                "/call.ogg",
                "audio/ogg",
                MAX_REMOTE_MEDIA_BYTES + 1,
                None,
                None,
            ),
            (
                "/asset/oversized",
                "audio/wav",
                MAX_REMOTE_AUDIO_BYTES + 1,
                Some("audio/wav"),
                Some("20 MB limit"),
            ),
            (
                "/asset/invalid",
                "image/png",
                16,
                Some("audio/wav"),
                Some("unsupported media type: image/png"),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_raw(vec![42; size], mime_type))
                .expect(1)
                .mount(&server)
                .await;
            let url = format!("{}{endpoint}", server.uri());
            let result =
                fetch_remote_media_as_base64(&url, declared, RemoteMediaPolicy::OPENAI, None).await;
            match expected_error {
                Some(expected_error) => {
                    let error = result.expect_err("download should be rejected");
                    assert!(matches!(error, Error::InvalidRequest(_)));
                    assert!(error.to_string().contains(expected_error), "{error}");
                }
                None => assert_eq!(result.unwrap().media_type, mime_type),
            }
        }

        Mock::given(method("GET"))
            .and(path("/asset/mismatched"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(vec![42; 16], "audio/mpeg"))
            .expect(1)
            .mount(&server)
            .await;
        let url = format!("{}/asset/mismatched", server.uri());
        let error = prepare_request_with_remote_media(
            audio_request(ProviderFormat::ChatCompletions, "audio/wav", &url),
            &openai_spec("test-model"),
            ProviderFormat::ChatCompletions,
            RemoteMediaPolicy::OPENAI,
            true,
            None,
        )
        .await
        .expect_err("a downloaded MP3 must not be accepted as declared WAV");
        assert!(matches!(error, Error::InvalidRequest(_)));
        assert!(error.to_string().contains("audio/mpeg"));
        assert!(
            error
                .to_string()
                .contains("does not match declared MIME type audio/wav")
        );
    }

    #[tokio::test]
    async fn playground_pdf_image_url_becomes_provider_document() {
        for url in [
            "data:application/pdf;base64,JVBERi0xLjQ=",
            "data:APPLICATION/PDF;base64,JVBERi0xLjQ=",
            "https://bucket.s3.amazonaws.com/opaque-key?X-Amz-Expires=3600&response-content-type=application%2Fpdf&response-content-disposition=attachment%3B%20filename%3D%22invoice.pdf%22",
            "https://bucket.s3.amazonaws.com/opaque-key?X-Amz-Expires=3600&response-content-disposition=attachment%3B%20filename%3D%22invoice.PDF%22",
            "https://bucket.s3.amazonaws.com/opaque-key?X-Amz-Expires=3600&response-content-type=application%2Fpdf",
        ] {
            for format in [
                ProviderFormat::ChatCompletions,
                ProviderFormat::Anthropic,
                ProviderFormat::VertexAnthropic,
                ProviderFormat::Responses,
            ] {
                let body = Bytes::from(lingua::serde_json::to_vec(&json!({
                    "model": "gpt-5-mini",
                    "messages": [{"role": "user", "content": [
                        {"type": "text", "text": "Extract this document"},
                        {"type": "image_url", "image_url": {"url": url}},
                        {"type": "image_url", "image_url": {"url": "https://example.com/image.png"}}
                    ]}]
                })).unwrap());
                let prepared = prepare_request_with_remote_media_and_fetch(
                    body,
                    &spec("gpt-5-mini", format),
                    format,
                    RemoteMediaPolicy::for_format(format).unwrap(),
                    |fetched_url| {
                        assert_eq!(fetched_url, url);
                        Box::pin(async {
                            Ok(MediaBlock {
                                media_type: "application/pdf".into(),
                                data: "JVBERi0xLjQ=".into(),
                            })
                        })
                    },
                )
                .await
                .unwrap();
                let actual: lingua::serde_json::Value =
                    lingua::serde_json::from_slice(&prepared.bytes).unwrap();
                let content = &actual["messages"][0]["content"];
                if format == ProviderFormat::ChatCompletions {
                    assert_eq!(content[1]["type"], "file");
                    assert_eq!(
                        content[1]["file"]["file_data"],
                        "data:application/pdf;base64,JVBERi0xLjQ="
                    );
                    assert_eq!(content[2]["type"], "image_url");
                } else if matches!(
                    format,
                    ProviderFormat::Anthropic | ProviderFormat::VertexAnthropic
                ) {
                    assert_eq!(content[1]["type"], "document");
                    assert_eq!(content[1]["source"]["type"], "base64");
                    assert_eq!(content[1]["source"]["media_type"], "application/pdf");
                    assert_eq!(content[1]["source"]["data"], "JVBERi0xLjQ=");
                    assert_eq!(content[2]["type"], "image");
                } else {
                    assert_eq!(actual["input"][0]["content"][1]["type"], "input_file");
                    assert_eq!(
                        actual["input"][0]["content"][1]["file_data"],
                        "data:application/pdf;base64,JVBERi0xLjQ="
                    );
                    assert_eq!(actual["input"][0]["content"][2]["type"], "input_image");
                }
            }
        }
    }

    #[tokio::test]
    async fn playground_pdf_normalization_distinguishes_inferred_and_explicit_filenames() {
        for format in [
            ProviderFormat::Anthropic,
            ProviderFormat::BedrockAnthropic,
            ProviderFormat::VertexAnthropic,
        ] {
            let unnamed_pdf = Bytes::from_static(br#"{"model":"playground-model","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:application/pdf;base64,JVBERi0xLjQ="}}]}]}"#);
            prepare_request_with_remote_media_and_fetch(
                unnamed_pdf,
                &spec("claude-sonnet-4-6", format),
                format,
                RemoteMediaPolicy::for_format(format).unwrap(),
                |_| panic!("inline PDFs must not fetch"),
            )
            .await
            .expect("an unnamed PDF must normalize without introducing a filename");

            let body = Bytes::from_static(br#"{"model":"playground-model","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:application/pdf;base64,JVBERi0xLjQ="}},{"type":"file","file":{"filename":"report.pdf","file_data":"data:application/pdf;base64,JVBERi0xLjQ="}}]}]}"#);
            let result = prepare_request_with_remote_media_and_fetch(
                body,
                &spec("claude-sonnet-4-6", format),
                format,
                RemoteMediaPolicy::for_format(format).unwrap(),
                |_| panic!("inline PDFs must not fetch"),
            )
            .await;
            let error =
                result.expect_err("an explicit filename must still be rejected by Anthropic");
            assert!(matches!(
                error,
                Error::Lingua(TransformError::FromUniversalFailed(_))
            ));
            assert!(error.to_string().contains("Lingua file filename"));
        }
    }

    #[tokio::test]
    async fn playground_pdf_normalization_preserves_native_fields() {
        let body = json!({
            "model": "gpt-5-mini", "custom": {"keep": true},
            "messages": [{"role": "user", "custom": 42, "content": [
                {"type": "image_url", "custom": "keep", "image_url": {
                    "url": "data:application/pdf;base64,JVBERi0xLjQ="
                }},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo=", "detail": "low"}},
                {"type": "file", "file": {"file_id": "file-existing"}}
            ]}]
        });
        let prepared = prepare_request_with_remote_media_and_fetch(
            Bytes::from(lingua::serde_json::to_vec(&body).unwrap()),
            &openai_spec("gpt-5-mini"),
            ProviderFormat::ChatCompletions,
            RemoteMediaPolicy::OPENAI,
            |_| panic!("inline PDFs must not fetch"),
        )
        .await
        .unwrap();
        let mut expected = body;
        expected["messages"][0]["content"][0] = json!({
            "type": "file", "custom": "keep", "file": {
                "filename": "file.pdf", "file_data": "data:application/pdf;base64,JVBERi0xLjQ="
            }
        });
        let actual: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&prepared.bytes).unwrap();
        assert_eq!(actual, expected);
        assert!(!prepared.lingua_passthrough);
    }

    #[tokio::test]
    async fn playground_pdf_download_errors_propagate() {
        for mismatched_type in [false, true] {
            let result = normalize_pdf_images(
                Bytes::from_static(br#"{"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.com/file.pdf?secret=token"}}]}]}"#),
                ProviderFormat::ChatCompletions,
                &mut move |_, _| Box::pin(async move {
                    if mismatched_type {
                        Ok(MediaBlock {media_type: "image/png".into(), data: "iVBORw0KGgo=".into()})
                    } else {
                        Err(Error::InvalidRequest("HTTP 403".into()))
                    }
                }),
            ).await.unwrap_err();
            assert!(matches!(result, Error::InvalidRequest(_)));
            assert!(!result.to_string().contains("secret=token"));
            assert!(result.to_string().contains(if mismatched_type {
                "application/pdf"
            } else {
                "HTTP 403"
            }));
        }
    }

    fn wav_fetch(
        expected_url: &'static str,
    ) -> impl for<'a> FnMut(&'a str) -> FetchMediaFuture<'a> {
        move |url| {
            assert_eq!(url, expected_url);
            Box::pin(async {
                Ok(MediaBlock {
                    media_type: "audio/wav".into(),
                    data: "cmlm".into(),
                })
            })
        }
    }

    #[test]
    fn policies_select_supported_target_formats() {
        assert_eq!(
            RemoteMediaPolicy::for_format(ProviderFormat::Google),
            Some(RemoteMediaPolicy::GOOGLE)
        );
        assert_eq!(
            RemoteMediaPolicy::for_format(ProviderFormat::BedrockAnthropic),
            Some(RemoteMediaPolicy::BEDROCK)
        );
        assert_eq!(
            RemoteMediaPolicy::for_format(ProviderFormat::Converse),
            Some(RemoteMediaPolicy::BEDROCK)
        );
        assert_eq!(
            RemoteMediaPolicy::for_format(ProviderFormat::ChatCompletions),
            Some(RemoteMediaPolicy::OPENAI)
        );
        assert_eq!(
            RemoteMediaPolicy::for_format(ProviderFormat::Anthropic),
            Some(RemoteMediaPolicy::NONE)
        );
    }

    #[tokio::test]
    async fn google_policy_inlines_remote_responses_file() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "gemini-3.1-pro-preview",
                "input": [{
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "Read this PDF."},
                        {
                            "type": "input_file",
                            "filename": "sample.pdf",
                            "file_url": "https://example.com/sample.pdf"
                        }
                    ]
                }]
            }))
            .expect("json"),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &google_spec("gemini-3.1-pro-preview"),
            ProviderFormat::Google,
            RemoteMediaPolicy::GOOGLE,
            |url| {
                assert_eq!(url, "https://example.com/sample.pdf");
                Box::pin(async {
                    Ok(MediaBlock {
                        media_type: "application/pdf".into(),
                        data: "cGRm".into(),
                    })
                })
            },
        )
        .await
        .expect("prepare request");

        assert_eq!(prepared.detected_format, Some(ProviderFormat::Responses));
        assert!(!prepared.lingua_passthrough);

        let request: lingua::providers::google::GenerateContentRequest =
            lingua::serde_json::from_slice(&prepared.bytes).expect("google request");
        let contents = request.contents.as_ref().expect("contents");
        let parts = contents[0].parts.as_ref().expect("parts");

        assert_eq!(parts[1].file_data, None);
        let inline_data = parts[1].inline_data.as_ref().expect("inline data");
        assert_eq!(inline_data.data.as_deref(), Some("cGRm"));
        assert_eq!(inline_data.mime_type.as_deref(), Some("application/pdf"));
    }

    #[tokio::test]
    async fn google_policy_inlines_remote_chat_audio() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "gpt-audio-1.5",
                "messages": [{
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "Judge this call."},
                        {
                            "type": "input_audio",
                            "input_audio": {
                                "data": "https://example.com/call.wav",
                                "format": "wav"
                            }
                        }
                    ]
                }]
            }))
            .expect("json"),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &google_spec("gemini-3.5-flash"),
            ProviderFormat::Google,
            RemoteMediaPolicy::GOOGLE,
            wav_fetch("https://example.com/call.wav"),
        )
        .await
        .expect("prepare request");

        let request: lingua::providers::google::GenerateContentRequest =
            lingua::serde_json::from_slice(&prepared.bytes).expect("google request");
        let contents = request.contents.as_ref().expect("contents");
        let parts = contents[0].parts.as_ref().expect("parts");
        let inline_data = parts[1].inline_data.as_ref().expect("inline data");

        assert_eq!(inline_data.mime_type.as_deref(), Some("audio/wav"));
        assert_eq!(inline_data.data.as_deref(), Some("cmlm"));
    }

    #[tokio::test]
    async fn openai_policy_inlines_remote_chat_audio() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "gpt-audio-1.5",
                "provider": {"order": ["anthropic"]},
                "messages": [{
                    "role": "user",
                    "name": "recording-owner",
                    "content": [{
                        "type": "input_audio",
                        "input_audio": {
                            "data": "https://example.com/call.wav",
                            "format": "wav"
                        }
                    }]
                }]
            }))
            .expect("json"),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &openai_spec("gpt-audio-1.5"),
            ProviderFormat::ChatCompletions,
            RemoteMediaPolicy::OPENAI,
            wav_fetch("https://example.com/call.wav"),
        )
        .await
        .expect("prepare request");

        let request: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&prepared.bytes).expect("OpenAI request");
        assert_eq!(
            request["messages"][0]["content"][0]["input_audio"]["data"],
            "cmlm"
        );
        assert_eq!(request["messages"][0]["name"], "recording-owner");
        assert_eq!(request["provider"]["order"][0], "anthropic");
    }

    #[tokio::test]
    async fn bedrock_remote_audio_is_rejected_without_fetching() {
        let body = Bytes::from_static(br#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"input_audio","input_audio":{"data":"https://example.com/audio.wav","format":"wav"}}]}]}"#);
        for format in [ProviderFormat::BedrockAnthropic, ProviderFormat::Converse] {
            let error = prepare_request_with_remote_media_and_fetch(
                body.clone(),
                &spec("test-model", format),
                format,
                RemoteMediaPolicy::BEDROCK,
                |_| panic!("unsupported audio must not trigger a fetch"),
            )
            .await
            .expect_err("Bedrock does not support audio input");
            assert!(matches!(error, Error::InvalidRequest(_)));
            assert!(
                error
                    .to_string()
                    .contains("remote audio input is unsupported")
            );
        }
    }

    #[tokio::test]
    async fn native_google_audio_validates_fetched_mime_type() {
        for (declared, fetched, compatible) in [
            ("audio/wav", "audio/mpeg", false),
            ("audio/mpeg", "audio/wav", false),
            ("audio/wav", "Audio/X-Wav; charset=binary", true),
            ("video/audio/wav", "audio/wav", true),
            ("audio/wav", "video/audio/wav", true),
            ("audio/mp3", "audio/mpeg", true),
            ("audio/flac", "audio/flac", true),
        ] {
            let fixture = |data: &str| {
                json!({
                    "contents": [{"role": "user", "parts": [{
                        "inlineData": {"mimeType": declared, "data": data}
                    }]}]
                })
            };
            let result = prepare_request_with_remote_media_and_fetch(
                Bytes::from(
                    lingua::serde_json::to_vec(&fixture("https://example.com/audio?secret=token"))
                        .unwrap(),
                ),
                &google_spec("gemini-3.5-flash"),
                ProviderFormat::Google,
                RemoteMediaPolicy::GOOGLE,
                move |_| {
                    Box::pin(async move {
                        Ok(MediaBlock {
                            media_type: fetched.into(),
                            data: "cmlm".into(),
                        })
                    })
                },
            )
            .await;
            if compatible {
                let actual: lingua::serde_json::Value =
                    lingua::serde_json::from_slice(&result.expect("compatible MIME type").bytes)
                        .unwrap();
                assert_eq!(actual, fixture("cmlm"));
            } else {
                let error = result.expect_err("incompatible MIME type must fail");
                assert!(matches!(error, Error::InvalidRequest(_)));
                let message = error.to_string();
                assert!(message.contains(declared));
                assert!(message.contains(fetched));
                assert!(!message.contains("secret=token"));
            }
        }
    }

    #[tokio::test]
    async fn native_google_audio_inlining_preserves_all_other_fields() {
        let fixture = |data: &str| {
            json!({
                "systemInstruction": {"parts": [{"text": "Keep this instruction"}]},
                "safetySettings": [{"category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "BLOCK_LOW_AND_ABOVE"}],
                "cachedContent": "cachedContents/example",
                "custom": {"keep": true},
                "contents": [{"role": "user", "custom": 42, "parts": [
                    {"text": "Listen"},
                    {"text": "Null", "inlineData": null},
                    {"inlineData": {"mimeType": "audio/wav", "data": data, "custom": true}, "custom": "part"}
                ]}]
            })
        };
        let prepared = prepare_request_with_remote_media_and_fetch(
            Bytes::from(
                lingua::serde_json::to_vec(&fixture("https://example.com/call.wav")).unwrap(),
            ),
            &google_spec("gemini-3.5-flash"),
            ProviderFormat::Google,
            RemoteMediaPolicy::GOOGLE,
            wav_fetch("https://example.com/call.wav"),
        )
        .await
        .expect("native Google audio prepares");
        let actual: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&prepared.bytes).unwrap();
        assert_eq!(actual, fixture("cmlm"));
        assert_eq!(prepared.detected_format, None);
        assert!(!prepared.lingua_passthrough);
    }

    #[tokio::test]
    async fn native_audio_inlining_changes_only_audio_data() {
        let fixture = |data: &str| {
            json!({
                "model": "gpt-audio-1.5",
                "provider": {"order": ["custom"]},
                "messages": [
                    {"role": "assistant"},
                    {"role": "assistant", "content": null},
                    {"role": "user", "name": "speaker", "custom": true, "content": [
                        {"type": "text", "text": "Listen"},
                        {"type": "text", "text": "Null", "input_audio": null},
                        {"type": "text", "text": "Not audio", "input_audio": {
                            "data": "https://example.com/do-not-fetch.wav", "format": "wav"
                        }},
                        {"type": "input_audio", "custom": 42, "input_audio": {
                            "data": data, "format": "wav", "custom": {"keep": true}
                        }}
                    ]}
                ]
            })
        };
        let body = Bytes::from(
            lingua::serde_json::to_vec(&fixture("https://example.com/call.wav")).unwrap(),
        );
        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &openai_spec("gpt-audio-1.5"),
            ProviderFormat::ChatCompletions,
            RemoteMediaPolicy::OPENAI,
            wav_fetch("https://example.com/call.wav"),
        )
        .await
        .expect("inline native audio");
        let actual: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&prepared.bytes).unwrap();
        assert_eq!(actual, fixture("cmlm"));
    }

    #[tokio::test]
    async fn remote_chat_audio_is_inlined_before_responses_upgrade() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "gpt-5.4-mini",
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "input_audio",
                        "input_audio": {
                            "data": "https://example.com/call.wav",
                            "format": "wav"
                        }
                    }]
                }],
                "reasoning_effort": "medium",
                "tools": [{
                    "type": "function",
                    "function": {"name": "get_weather", "parameters": {"type": "object"}}
                }]
            }))
            .expect("json"),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &openai_spec("gpt-5.4-mini"),
            ProviderFormat::ChatCompletions,
            RemoteMediaPolicy::OPENAI,
            wav_fetch("https://example.com/call.wav"),
        )
        .await
        .expect("audio is inlined before transform");

        let transformed = lingua::transform_request(
            prepared.bytes,
            ProviderFormat::ChatCompletions,
            Some("gpt-5.4-mini"),
        )
        .expect("request upgrades to Responses");
        let lingua::TransformResult::Transformed {
            bytes,
            actual_target_format,
            ..
        } = transformed.result
        else {
            panic!("reasoning plus tools must transform to Responses");
        };
        assert_eq!(actual_target_format, ProviderFormat::Responses);
        let response: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&bytes).expect("Responses request JSON");
        assert_eq!(
            response["input"][0]["content"][0]["input_audio"]["data"],
            "cmlm"
        );
    }

    #[tokio::test]
    async fn openai_policy_passthrough_does_not_convert_native_refusal_without_remote_audio() {
        let body = Bytes::from_static(
            br#"{"model":"gpt-4o","messages":[{"role":"assistant","content":[{"type":"refusal","refusal":"I can't help with that."}]}]}"#,
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body.clone(),
            &openai_spec("gpt-4o"),
            ProviderFormat::ChatCompletions,
            RemoteMediaPolicy::OPENAI,
            |_url| panic!("a request without remote audio must not fetch media"),
        )
        .await
        .expect("native request passes through without universal conversion");

        assert_eq!(prepared.bytes, body);
        assert!(prepared.lingua_passthrough);
    }

    #[tokio::test]
    async fn remote_audio_rejects_mismatched_content_type() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "gpt-audio-1.5",
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "input_audio",
                        "input_audio": {
                            "data": "https://example.com/call.wav",
                            "format": "wav"
                        }
                    }]
                }]
            }))
            .expect("json"),
        );

        let error = prepare_request_with_remote_media_and_fetch(
            body,
            &google_spec("gemini-3.5-flash"),
            ProviderFormat::Google,
            RemoteMediaPolicy::GOOGLE,
            |_url| {
                Box::pin(async {
                    Ok(MediaBlock {
                        media_type: "audio/mpeg".into(),
                        data: "cmlm".into(),
                    })
                })
            },
        )
        .await
        .expect_err("mismatched audio content type should fail");

        assert!(matches!(error, Error::InvalidRequest(_)));
        assert!(error.to_string().contains("audio/mpeg"));
        assert!(error.to_string().contains("audio/wav"));
    }

    #[tokio::test]
    async fn google_policy_does_not_fetch_data_or_gcs_urls() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "gemini-3.1-pro-preview",
                "input": [{
                    "role": "user",
                    "content": [
                        {
                            "type": "input_file",
                            "filename": "inline.pdf",
                            "file_data": "data:application/pdf;base64,cGRm"
                        },
                        {
                            "type": "input_file",
                            "filename": "stored.pdf",
                            "file_url": "gs://bucket/stored.pdf"
                        }
                    ]
                }]
            }))
            .expect("json"),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &google_spec("gemini-3.1-pro-preview"),
            ProviderFormat::Google,
            RemoteMediaPolicy::GOOGLE,
            |_url| Box::pin(async { panic!("should not fetch a non-HTTP media URL") }),
        )
        .await
        .expect("prepare request");

        let request: lingua::providers::google::GenerateContentRequest =
            lingua::serde_json::from_slice(&prepared.bytes).expect("google request");
        let contents = request.contents.as_ref().expect("contents");
        let parts = contents[0].parts.as_ref().expect("parts");

        assert!(
            parts[0]
                .inline_data
                .as_ref()
                .is_some_and(|inline_data| inline_data.data.is_some())
        );
        assert_eq!(
            parts[1]
                .file_data
                .as_ref()
                .and_then(|file_data| file_data.file_uri.as_deref()),
            Some("gs://bucket/stored.pdf")
        );
    }

    #[tokio::test]
    async fn remote_media_fetch_uses_additional_ca_bundle() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "gemini-3.1-pro-preview",
                "input": [{
                    "role": "user",
                    "content": [{
                        "type": "input_file",
                        "filename": "sample.pdf",
                        "file_url": "https://93.184.216.34/sample.pdf"
                    }]
                }]
            }))
            .expect("json"),
        );

        let error = prepare_request_with_remote_media(
            body,
            &google_spec("gemini-3.1-pro-preview"),
            ProviderFormat::Google,
            RemoteMediaPolicy::GOOGLE,
            true,
            Some("not a certificate"),
        )
        .await
        .expect_err("certificate-free bundle should fail before sending the request");

        assert!(
            error
                .to_string()
                .contains("additional CA bundle contains no certificates")
        );
    }

    #[tokio::test]
    async fn google_policy_strips_claude_code_attribution() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&json!({
                "model": "claude-sonnet-4-6",
                "max_tokens": 1024,
                "system": [{
                    "type": "text",
                    "text": "x-anthropic-billing-header: cc_version=1.2.3; cch=changing-hash;"
                }],
                "messages": [{"role": "user", "content": "Hello."}]
            }))
            .expect("json"),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &google_spec("gemini-3.1-pro-preview"),
            ProviderFormat::Google,
            RemoteMediaPolicy::GOOGLE,
            |_url| Box::pin(async { panic!("request has no remote media") }),
        )
        .await
        .expect("prepare request");

        let text = String::from_utf8(prepared.bytes.to_vec()).expect("UTF-8 JSON");
        assert!(!text.contains("x-anthropic-billing-header"));
        assert!(!text.contains("changing-hash"));
    }
}
