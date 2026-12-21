//! Direct desktop attachments never enter the durable attachment queue.
use super::{ClientError, Submission};
use acp_client::prompt::{AudioContent, ContentBlock, ImageContent, MAX_INPUT_BYTES};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use std::cell::Cell;

pub(crate) struct Media {
    image: bool,
    audio: bool,
    marker: String,
    blocks: Cell<Option<Vec<ContentBlock>>>,
}

pub(crate) fn prepare(
    submission: Submission,
) -> Result<(Option<String>, Option<Media>), ClientError> {
    let (mut text, attachments) = match submission {
        Submission::QueueHead => return Ok((None, None)),
        Submission::Text(text) => return Ok((Some(text), None)),
        Submission::Media { text, attachment } => (text, vec![attachment]),
        Submission::Attachments { text, attachments } => (text, attachments),
    };
    if text.trim().is_empty() {
        return Err(ClientError::EmptyPrompt);
    }
    if attachments.is_empty() {
        return Err(ClientError::InvalidBlock);
    }
    if attachments.len() > 8 || text.len() > MAX_INPUT_BYTES {
        return Err(ClientError::InputLimit);
    }
    let mut bytes = 0;
    let mut marker = String::new();
    let mut blocks = vec![text.clone().into()];
    let (mut image, mut audio) = (false, false);
    for attachment in attachments {
        let info = attachment.info();
        bytes += attachment.bytes().len();
        if bytes > 4 * 1024 * 1024 {
            return Err(ClientError::InputLimit);
        }
        if !matches!(
            info.mime_type.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "audio/wav" | "audio/mpeg"
        ) {
            return Err(ClientError::InvalidBlock);
        }
        marker.push_str(&format!(
            "\n\n[附件 · {} · {} B · {}]",
            info.mime_type, info.bytes, info.sha256
        ));
        let data = BASE64_STANDARD.encode(attachment.bytes());
        blocks.push(if info.is_audio() {
            audio = true;
            ContentBlock::Audio(AudioContent::new(data, info.mime_type.clone()))
        } else {
            image = true;
            ContentBlock::Image(ImageContent::new(data, info.mime_type.clone()))
        });
    }
    // Avoid binding an unsendable request. Count JSON escaping as well as base64.
    check_budget(&blocks)?;
    text.push_str(&marker);
    Ok((
        Some(text),
        Some(Media {
            image,
            audio,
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
        for (required, support, kind) in
            [(self.image, image, "image"), (self.audio, audio, "audio")]
        {
            if !required {
                continue;
            }
            match support {
                Some(true) => {}
                Some(false) => return Err(ClientError::UnsupportedBlock(kind)),
                None => return Err(ClientError::UnconfirmedBlock(kind)),
            }
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_media_checks_every_capability_and_preserves_order() {
        let image = crate::Attachment::new("image/png", b"\x89PNG\r\n\x1a\n".to_vec()).unwrap();
        let audio = crate::Attachment::audio("audio/wav", b"RIFF\x04\0\0\0WAVE".to_vec()).unwrap();
        let request = |attachments| Submission::Attachments {
            text: "review".into(),
            attachments,
        };
        assert!(prepare(request(vec![])).is_err());
        assert!(prepare(request(vec![image.clone(); 9])).is_err());
        let (receipt, media) = prepare(request(vec![image, audio])).unwrap();
        let media = media.unwrap();
        assert!(media.check(Some(true), None).is_err());
        assert!(media.check(Some(false), Some(true)).is_err());
        media.check(Some(true), Some(true)).unwrap();
        let receipt = receipt.unwrap();
        assert!(receipt.find("image/png").unwrap() < receipt.find("audio/wav").unwrap());
        assert!(matches!(
            media.take(&receipt).unwrap().as_slice(),
            [
                ContentBlock::Text(_),
                ContentBlock::Image(_),
                ContentBlock::Audio(_)
            ]
        ));
        assert!(media.take(&receipt).is_err());
    }
}
