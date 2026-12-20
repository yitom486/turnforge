//! Direct desktop attachments never enter the durable attachment queue.
use super::{ClientError, Submission};
use acp_client::prompt::{AudioContent, ContentBlock, ImageContent, MAX_INPUT_BYTES};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use std::cell::Cell;

pub(crate) struct Media {
    audio: bool,
    marker: String,
    blocks: Cell<Option<Vec<ContentBlock>>>,
}

pub(crate) fn prepare(
    submission: Submission,
) -> Result<(Option<String>, Option<Media>), ClientError> {
    let (mut text, attachment) = match submission {
        Submission::QueueHead => return Ok((None, None)),
        Submission::Text(text) => return Ok((Some(text), None)),
        Submission::Media { text, attachment } => (text, attachment),
    };
    if text.trim().is_empty() {
        return Err(ClientError::EmptyPrompt);
    }
    let info = attachment.info();
    if info.bytes > 4 * 1024 * 1024 || text.len() > MAX_INPUT_BYTES {
        return Err(ClientError::InputLimit);
    }
    if !matches!(
        info.mime_type.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "audio/wav" | "audio/mpeg"
    ) {
        return Err(ClientError::InvalidBlock);
    }
    let marker = format!(
        "\n\n[附件 · {} · {} B · {}]",
        info.mime_type, info.bytes, info.sha256
    );
    let data = BASE64_STANDARD.encode(attachment.bytes());
    let block = if info.is_audio() {
        ContentBlock::Audio(AudioContent::new(data, info.mime_type.clone()))
    } else {
        ContentBlock::Image(ImageContent::new(data, info.mime_type.clone()))
    };
    let blocks = vec![text.clone().into(), block];
    // Avoid binding an unsendable request. Count JSON escaping as well as base64.
    check_budget(&blocks)?;
    text.push_str(&marker);
    Ok((
        Some(text),
        Some(Media {
            audio: info.is_audio(),
            marker,
            blocks: Cell::new(Some(blocks)),
        }),
    ))
}
/// The upstream validator is private and runs after receipt binding. Check the
/// same serialized limit before opening a session for a large text submission.
pub(super) fn check_text(text: &str) -> Result<(), ClientError> {
    if text.len() > MAX_INPUT_BYTES {
        return Err(ClientError::InputLimit);
    }
    // Each input byte takes at most six JSON bytes, plus a fixed block header.
    if text.len() > (MAX_INPUT_BYTES - 128) / 6 {
        check_budget(&[text.to_owned().into()])?;
    }
    Ok(())
}
fn check_budget(blocks: &[ContentBlock]) -> Result<(), ClientError> {
    serde_json::to_writer(Counter(0), blocks).map_err(|_| ClientError::InputLimit)
}
struct Counter(usize);
impl std::io::Write for Counter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0 += data.len();
        if self.0 > MAX_INPUT_BYTES {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Media {
    pub fn check(&self, image: Option<bool>, audio: Option<bool>) -> Result<(), ClientError> {
        let (support, kind) = if self.audio {
            (audio, "audio")
        } else {
            (image, "image")
        };
        match support {
            Some(true) => Ok(()),
            Some(false) => Err(ClientError::UnsupportedBlock(kind)),
            None => Err(ClientError::UnconfirmedBlock(kind)),
        }
    }
    pub fn take(&self, receipt: &str) -> Result<Vec<ContentBlock>, ClientError> {
        let blocks = self.blocks.take().ok_or(ClientError::InvalidBlock)?;
        let Some(ContentBlock::Text(text)) = blocks.first() else {
            return Err(ClientError::InvalidBlock);
        };
        if receipt.strip_suffix(&self.marker) != Some(text.text.as_str()) {
            return Err(ClientError::InvalidBlock);
        }
        Ok(blocks)
    }
}
