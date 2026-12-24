//! Sending to a group over the platform connection and waiting for the echo.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use qbot_agent::{Delivered, Delivery, DeliveryError, OutSegment};
use qbot_context::ChatLine;
use qbot_core::{GroupId, marker};
use serde_json::{Value, json};

use crate::bridge::{Bridge, CallError};
use crate::echo::{ECHO_TIMEOUT, Echo, EchoBoard};
use crate::intake::Intake;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryTimeouts {
    /// How long the platform may take to accept a send.
    pub action: Duration,
    /// How long to wait for the bot's own message after acceptance ([`ECHO_TIMEOUT`]).
    pub echo: Duration,
}

impl Default for DeliveryTimeouts {
    fn default() -> Self {
        Self {
            action: Duration::from_secs(10),
            echo: ECHO_TIMEOUT,
        }
    }
}

impl DeliveryTimeouts {
    /// How long the platform may take to accept a message with `picture_bytes` of pictures. It
    /// uploads them before it answers, and NapCat allows its own upload ten seconds and one more
    /// for every 256 KiB. Giving up before it does would call a message unconfirmed that is still
    /// on its way, so a picture gets the same allowance and a little for the way there and back.
    fn action_with(&self, picture_bytes: usize) -> Duration {
        if picture_bytes == 0 {
            return self.action;
        }
        self.action
            + Duration::from_secs(5)
            + Duration::from_secs_f64(picture_bytes as f64 / f64::from(256 * 1024))
    }
}

pub struct OneBotDelivery {
    bridge: Arc<Bridge>,
    echoes: Arc<EchoBoard>,
    intake: Arc<dyn Intake>,
    timeouts: DeliveryTimeouts,
}

impl std::fmt::Debug for OneBotDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OneBotDelivery")
            .field("timeouts", &self.timeouts)
            .finish_non_exhaustive()
    }
}

impl OneBotDelivery {
    pub fn new(
        bridge: Arc<Bridge>,
        echoes: Arc<EchoBoard>,
        intake: Arc<dyn Intake>,
        timeouts: DeliveryTimeouts,
    ) -> Self {
        Self {
            bridge,
            echoes,
            intake,
            timeouts,
        }
    }

    /// Put the source of a drawn picture into the archived line, whose echo could only say
    /// `[image]`. The message is in the group whatever happens here, so a failure is logged and
    /// the line stays as it is.
    async fn note_source(&self, group: GroupId, echo: Echo, source: &str) -> ChatLine {
        let Echo { mut line, ordinal } = echo;
        let block = marker::typst_block(source);
        match self
            .intake
            .replace_own_picture(group, ordinal, &block)
            .await
        {
            Ok(Some(text)) => line.text = text,
            Ok(None) => tracing::warn!(
                group = group.get(),
                message = line.message.get(),
                "the line of a drawn picture shows no picture; its source is not kept"
            ),
            Err(error) => tracing::warn!(
                group = group.get(),
                message = line.message.get(),
                %error,
                "the source of a drawn picture could not be kept"
            ),
        }
        line
    }
}

fn wire(segment: &OutSegment) -> Value {
    match segment {
        OutSegment::Text(text) => json!({"type": "text", "data": {"text": text}}),
        OutSegment::At(account) => json!({"type": "at", "data": {"qq": account.get().to_string()}}),
        OutSegment::Reply(message) => {
            json!({"type": "reply", "data": {"id": message.get().to_string()}})
        }
        OutSegment::Face(id) => json!({"type": "face", "data": {"id": id.to_string()}}),
        OutSegment::Dice => json!({"type": "dice", "data": {}}),
        OutSegment::Rps => json!({"type": "rps", "data": {}}),
        OutSegment::Contact(account) => {
            json!({"type": "contact", "data": {"type": "qq", "id": account.get().to_string()}})
        }
        // Inline: the platform runs in another container and cannot read our files.
        OutSegment::Drawing(drawing) => {
            json!({"type": "image", "data": {"file": format!("base64://{}", STANDARD.encode(&drawing.png))}})
        }
    }
}

#[async_trait]
impl Delivery for OneBotDelivery {
    async fn send(
        &self,
        group: GroupId,
        segments: Vec<OutSegment>,
    ) -> Result<Delivered, DeliveryError> {
        let params = json!({
            "group_id": group.get(),
            "message": segments.iter().map(wire).collect::<Vec<_>>(),
        });
        let drawing = segments.iter().find_map(|segment| match segment {
            OutSegment::Drawing(drawing) => Some(drawing),
            _ => None,
        });
        let timeout = self
            .timeouts
            .action_with(drawing.map_or(0, |d| d.png.len()));
        let response = self
            .bridge
            .call("send_group_msg", params, timeout)
            .await
            .map_err(|e| match e {
                CallError::Disconnected => {
                    DeliveryError::Unavailable("not connected to the platform".into())
                }
                // The action went out; the platform may have sent the message.
                CallError::Lost | CallError::TimedOut(_) => {
                    DeliveryError::Unconfirmed(e.to_string())
                }
            })?;
        if !response.ok {
            let detail = if response.detail.is_empty() {
                format!("retcode {}", response.retcode)
            } else {
                response.detail
            };
            return Err(DeliveryError::Rejected(detail));
        }
        let Some(message) = response.message_id else {
            return Err(DeliveryError::Unconfirmed(
                "the platform accepted the send but returned no message id".into(),
            ));
        };
        match self.echoes.wait(group, message, self.timeouts.echo).await {
            Some(echo) => Ok(Delivered {
                echo: match drawing {
                    Some(drawing) => self.note_source(group, echo, &drawing.source).await,
                    None => echo.line,
                },
            }),
            None => Err(DeliveryError::Unconfirmed(
                "the platform did not report the sent message".into(),
            )),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use qbot_core::AccountId;

    use super::*;

    #[test]
    fn a_picture_gets_at_least_the_time_napcat_gives_its_upload() {
        let timeouts = DeliveryTimeouts::default();
        assert_eq!(timeouts.action_with(0), timeouts.action);
        let mebibyte = timeouts.action_with(1024 * 1024);
        assert!(mebibyte > Duration::from_secs(10 + 4), "{mebibyte:?}");
    }

    #[test]
    fn a_contact_card_is_napcats_contact_segment_for_a_qq_account() {
        assert_eq!(
            wire(&OutSegment::Contact(AccountId::new(12345).unwrap())),
            json!({"type": "contact", "data": {"type": "qq", "id": "12345"}})
        );
    }
}
