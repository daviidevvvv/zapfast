//! Meta AI messages.
//!
//! A message that invokes Meta AI arrives wrapped in `bot_invoke_message`, and
//! Meta AI answers with a `rich_response_message`: a list of parts, each text,
//! code, a table, a formula, an image, or a map. The parts that are text at
//! heart become one text message, code in a WhatsApp monospace block; a reply
//! may also carry a newer unified JSON response alongside legacy parts.
//! Unknown or non-text formats remain unsupported rather than being executed.

use super::*;
use whatsapp_rust::waproto::whatsapp::AIRichResponseMessage;
use whatsapp_rust::waproto::whatsapp::AIRichResponseSubMessage;

/// What an unreadable reply is called in its placeholder.
const UNREADABLE: &str = "Meta AI reply";

/// The message inside a Meta AI invocation, unwrapped like the library's own
/// wrappers.
pub(super) fn invoked(base: &wa::Message) -> Option<&wa::Message> {
    base.bot_invoke_message
        .as_option()
        .or_else(|| base.bot_forwarded_message.as_option())
        .and_then(|wrapper| wrapper.message.as_option())
        .map(|inner| inner.base_message())
}

/// Only a placeholder produced by the bot parser needs a retained edit body.
pub(super) fn is_unreadable(content: &Content) -> bool {
    matches!(content, Content::Unsupported { what } if what == UNREADABLE)
}

/// A rich response as the text it reads as.
pub(super) fn content(reply: &AIRichResponseMessage) -> Content {
    let mut parts: Vec<String> = reply.submessages.iter().filter_map(part).collect();
    if let Some(unified) = reply
        .unified_response
        .as_option()
        .and_then(|response| response.data.as_deref())
        .and_then(unified_parts)
    {
        // Both representations may coexist. Keep legacy formatting and append
        // new text, but do not display exact duplicate parts.
        for text in unified {
            if !parts.iter().any(|existing| existing.trim() == text.trim()) {
                parts.push(text);
            }
        }
    }
    if parts.is_empty() {
        return Content::Unsupported {
            what: UNREADABLE.to_owned(),
        };
    }
    Content::Text {
        text: parts.join("\n\n"),
        preview: None,
    }
}

/// Decode only explicit text primitives in a known GenAI section layout.
/// Other metadata, HTML, and interactive actions are not executed or displayed
/// as if they were normal messages.
fn unified_parts(data: &[u8]) -> Option<Vec<String>> {
    const MAX_JSON: usize = 2 * 1024 * 1024;
    const MAX_TEXT: usize = 256 * 1024;
    if data.is_empty() || data.len() > MAX_JSON {
        return None;
    }
    // Deserialize only the known layout. Ignored fields never form a JSON
    // Value tree, and only explicit text primitives can become chat content.
    #[derive(serde::Deserialize)]
    struct Response {
        sections: Vec<Section>,
    }
    #[derive(serde::Deserialize)]
    struct Section {
        #[serde(default)]
        view_model: Option<Layout>,
    }
    #[derive(serde::Deserialize)]
    struct Layout {
        #[serde(default)]
        primitive: Option<Primitive>,
        #[serde(default)]
        primitives: Vec<Primitive>,
    }
    #[derive(serde::Deserialize)]
    struct Primitive {
        #[serde(default, rename = "__typename")]
        kind: Option<String>,
        #[serde(default)]
        text: Option<String>,
    }
    let response: Response = match serde_json::from_slice(data) {
        Ok(response) => response,
        Err(_) => return unified_parts_compat(data, MAX_TEXT),
    };
    let mut parts = Vec::new();
    let mut total = 0usize;
    for section in response.sections {
        let Some(layout) = section.view_model else {
            continue;
        };
        for primitive in layout.primitive.into_iter().chain(layout.primitives) {
            if !matches!(
                primitive.kind.as_deref(),
                Some("FOATextPrimitive" | "GenAIMarkdownTextUXPrimitive")
            ) {
                continue;
            }
            let Some(text) = primitive.text.as_deref() else {
                continue;
            };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            total = total.checked_add(text.len())?.checked_add(2)?;
            if total > MAX_TEXT {
                return None;
            }
            parts.push(text.to_owned());
        }
    }
    (!parts.is_empty()).then_some(parts)
}

// Unknown or nullable section layouts must not hide valid text in other
// sections. Use the same text-only allowlist and size limit on fallback.
fn unified_parts_compat(data: &[u8], max_text: usize) -> Option<Vec<String>> {
    let response: serde_json::Value = serde_json::from_slice(data).ok()?;
    let mut parts = Vec::new();
    let mut total = 0usize;
    for section in response.get("sections")?.as_array()? {
        let Some(layout) = section.get("view_model") else {
            continue;
        };
        let single = layout.get("primitive").into_iter();
        let multiple = layout
            .get("primitives")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten();
        for primitive in single.chain(multiple) {
            if !matches!(
                primitive
                    .get("__typename")
                    .and_then(serde_json::Value::as_str),
                Some("FOATextPrimitive" | "GenAIMarkdownTextUXPrimitive")
            ) {
                continue;
            }
            let Some(text) = primitive.get("text").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            total = total.checked_add(text.len())?.checked_add(2)?;
            if total > max_text {
                return None;
            }
            parts.push(text.to_owned());
        }
    }
    (!parts.is_empty()).then_some(parts)
}

fn part(part: &AIRichResponseSubMessage) -> Option<String> {
    let mut pieces = Vec::new();
    if let Some(text) = part
        .message_text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        pieces.push(text.trim_end().to_owned());
    }
    if let Some(code) = part.code_metadata.as_option() {
        let body: String = code
            .code_blocks
            .iter()
            .filter_map(|block| block.code_content.as_deref())
            .collect();
        let body = body.trim_matches('\n');
        if !body.trim().is_empty() {
            pieces.push(format!("```\n{body}\n```"));
        }
    }
    if let Some(table) = part.table_metadata.as_option() {
        let rows = table
            .title
            .iter()
            .filter(|title| !title.trim().is_empty())
            .cloned()
            .chain(
                table
                    .rows
                    .iter()
                    .filter(|row| !row.items.is_empty())
                    .map(|row| row.items.join(" | ")),
            )
            .collect::<Vec<_>>();
        if !rows.is_empty() {
            pieces.push(rows.join("\n"));
        }
    }
    if let Some(text) = part
        .latex_metadata
        .as_option()
        .and_then(|latex| latex.text.as_deref())
        .filter(|text| !text.trim().is_empty())
    {
        pieces.push(text.trim_end().to_owned());
    }
    if let Some(text) = part
        .image_metadata
        .as_option()
        .and_then(|image| image.image_text.as_deref())
        .filter(|text| !text.trim().is_empty())
    {
        pieces.push(text.trim_end().to_owned());
    }
    (!pieces.is_empty()).then(|| pieces.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::waproto::whatsapp::{
        AIRichResponseCodeMetadata, AIRichResponseMapMetadata, AIRichResponseTableMetadata,
        ai_rich_response_code_metadata::AIRichResponseCodeBlock,
        ai_rich_response_table_metadata::AIRichResponseTableRow,
    };

    fn text(text: &str) -> AIRichResponseSubMessage {
        {
            let mut proto = AIRichResponseSubMessage::default();
            proto.message_text = Some(text.into());
            proto
        }
    }

    fn reply(parts: Vec<AIRichResponseSubMessage>) -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.rich_response_message = MessageField::some({
                let mut proto = AIRichResponseMessage::default();
                proto.submessages = parts;
                proto
            });
            // Bot replies carry their bot metadata here.
            proto.message_context_info = MessageField::some(wa::MessageContextInfo::default());
            proto
        }
    }

    fn unified_reply(data: Vec<u8>, parts: Vec<AIRichResponseSubMessage>) -> wa::Message {
        let mut unified =
            whatsapp_rust::waproto::whatsapp::AIRichResponseUnifiedResponse::default();
        unified.data = Some(data);
        let mut rich = AIRichResponseMessage::default();
        rich.submessages = parts;
        rich.unified_response = MessageField::some(unified);
        let mut message = wa::Message::default();
        message.rich_response_message = MessageField::some(rich);
        message
    }

    #[test]
    fn a_unified_reply_without_legacy_parts_is_readable() {
        let data = serde_json::json!({
            "sections": [
                {"view_model": {"primitive": {
                    "__typename": "GenAIMarkdownTextUXPrimitive",
                    "text": "**Hello** from Muse"
                }}},
                {"view_model": {"primitives": [
                    {"__typename": "FOATextPrimitive", "text": "Second paragraph"},
                    {"__typename": "GenAIFooterActionPrimitive", "text": "Do not execute"},
                    {"__typename": "FOAHtmlPrimitiveDemoDONOTUSE", "payload": "<script>unsafe</script>"}
                ]}}
            ]
        });
        let message = unified_reply(serde_json::to_vec(&data).unwrap(), Vec::new());
        assert_eq!(
            classify(&message),
            Some(Content::text("**Hello** from Muse\n\nSecond paragraph"))
        );
    }

    #[test]
    fn an_unknown_or_malformed_unified_reply_stays_unsupported() {
        for data in [
            b"not JSON".to_vec(),
            br#"{"sections":[{"view_model":{"primitive":{"__typename":"Unknown","text":"private metadata"}}}]}"#.to_vec(),
            br#"{"text":"not a response section"}"#.to_vec(),
            vec![b' '; 2 * 1024 * 1024 + 1],
        ] {
            assert_eq!(
                classify(&unified_reply(data, Vec::new())),
                Some(Content::Unsupported {
                    what: UNREADABLE.into()
                })
            );
        }
    }

    #[test]
    fn a_forwarded_unified_reply_remains_readable() {
        let reply = unified_reply(
            br#"{"sections":[{"view_model":{"primitive":{"__typename":"FOATextPrimitive","text":"Forwarded answer"}}}]}"#.to_vec(),
            Vec::new(),
        );
        let mut message = wa::Message::default();
        message.bot_forwarded_message = MessageField::some({
            let mut wrapper = wa::message::FutureProofMessage::default();
            wrapper.message = MessageField::some(reply);
            wrapper
        });
        assert_eq!(classify(&message), Some(Content::text("Forwarded answer")));
    }

    #[test]
    fn a_legacy_reply_does_not_duplicate_unified_text() {
        let message = unified_reply(
            br#"{"sections":[{"view_model":{"primitive":{"__typename":"FOATextPrimitive","text":"Legacy"}}}]}"#.to_vec(),
            vec![text("Legacy")],
        );
        assert_eq!(classify(&message), Some(Content::text("Legacy")));
    }

    #[test]
    fn unfamiliar_sections_do_not_hide_readable_text() {
        let message = unified_reply(
            br#"{"sections":[null,{"view_model":{"primitives":null}},{"view_model":{"primitive":{"__typename":"FOATextPrimitive","text":"Readable"}}}]}"#.to_vec(),
            Vec::new(),
        );
        assert_eq!(classify(&message), Some(Content::text("Readable")));
    }

    #[test]
    fn mixed_replies_keep_new_text_without_repeating_legacy_text() {
        let message = unified_reply(
            br#"{"sections":[{"view_model":{"primitives":[{"__typename":"FOATextPrimitive","text":"Legacy"},{"__typename":"GenAIMarkdownTextUXPrimitive","text":"New paragraph"},{"__typename":"FOATextPrimitive","text":"New paragraph"},{"__typename":"GenAIFooterActionPrimitive","text":"Not an action to execute"}]}}]}"#.to_vec(),
            vec![text("Legacy")],
        );
        assert_eq!(
            classify(&message),
            Some(Content::text("Legacy\n\nNew paragraph"))
        );
    }

    #[test]
    fn a_rich_reply_reads_as_one_text_message() {
        let code = {
            let mut proto = AIRichResponseSubMessage::default();
            proto.code_metadata = MessageField::some({
                let mut proto = AIRichResponseCodeMetadata::default();
                proto.code_language = Some("rust".into());
                proto.code_blocks = ["fn main() ", "{}", "\n"]
                    .into_iter()
                    .map(|piece| {
                        let mut proto = AIRichResponseCodeBlock::default();
                        proto.code_content = Some(piece.into());
                        proto
                    })
                    .collect();
                proto
            });
            proto
        };
        let table = {
            let mut proto = AIRichResponseSubMessage::default();
            proto.table_metadata = MessageField::some({
                let mut proto = AIRichResponseTableMetadata::default();
                proto.title = Some("Planets".into());
                proto.rows = vec![
                    {
                        let mut proto = AIRichResponseTableRow::default();
                        proto.items = vec!["Name".into(), "Moons".into()];
                        proto.is_heading = Some(true);
                        proto
                    },
                    {
                        let mut proto = AIRichResponseTableRow::default();
                        proto.items = vec!["Mars".into(), "2".into()];
                        proto.is_heading = None;
                        proto
                    },
                ];
                proto
            });
            proto
        };
        let map = {
            let mut proto = AIRichResponseSubMessage::default();
            proto.map_metadata = MessageField::some(AIRichResponseMapMetadata::default());
            proto
        };
        let message = reply(vec![text("Here you go:\n"), code, table, map]);
        assert_eq!(
            classify(&message),
            Some(Content::text(
                "Here you go:\n\n```\nfn main() {}\n```\n\nPlanets\nName | Moons\nMars | 2"
            ))
        );
    }

    #[test]
    fn a_reply_without_readable_parts_is_a_placeholder() {
        let map = {
            let mut proto = AIRichResponseSubMessage::default();
            proto.map_metadata = MessageField::some(AIRichResponseMapMetadata::default());
            proto
        };
        for message in [reply(Vec::new()), reply(vec![map, text("  ")])] {
            assert_eq!(
                classify(&message),
                Some(Content::Unsupported {
                    what: UNREADABLE.into()
                })
            );
        }
    }

    #[test]
    fn a_reply_keeps_its_quote() {
        let message = {
            let mut proto = wa::Message::default();
            proto.rich_response_message = MessageField::some({
                let mut proto = AIRichResponseMessage::default();
                proto.submessages = vec![text("Answer")];
                proto.context_info = MessageField::some({
                    let mut proto = wa::ContextInfo::default();
                    proto.stanza_id = Some("question".into());
                    proto
                });
                proto
            });
            proto
        };
        assert_eq!(
            context_of(&message).and_then(|context| context.stanza_id.as_deref()),
            Some("question")
        );
    }

    #[test]
    fn an_invocation_shows_the_message_inside_it() {
        let invocation = {
            let mut proto = wa::Message::default();
            proto.bot_invoke_message = MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.extended_text_message = MessageField::some({
                        let mut proto = wa::message::ExtendedTextMessage::default();
                        proto.text = Some("@Meta AI what is a moth?".into());
                        proto.context_info = MessageField::some({
                            let mut proto = wa::ContextInfo::default();
                            proto.mentioned_jid = vec!["fixture@bot".into()];
                            proto
                        });
                        proto
                    });
                    proto
                });
                proto
            });
            proto.message_context_info = MessageField::some(wa::MessageContextInfo::default());
            proto
        };
        assert_eq!(
            classify(&invocation),
            Some(Content::text("@Meta AI what is a moth?"))
        );
        assert_eq!(mentioned_of(&invocation), ["fixture@bot"]);
    }

    #[test]
    fn unknown_content_with_context_info_is_a_placeholder_and_metadata_alone_is_not() {
        let unknown = {
            let mut proto = wa::Message::default();
            proto.music_message = MessageField::some({
                let mut proto = wa::message::MusicMessage::default();
                proto.song_uri = Some("https://example.invalid/song".into());
                proto
            });
            proto.message_context_info = MessageField::some(wa::MessageContextInfo::default());
            proto
        };
        assert!(matches!(
            classify(&unknown),
            Some(Content::Unsupported { .. })
        ));
        let metadata = {
            let mut proto = wa::Message::default();
            proto.message_context_info = MessageField::some(wa::MessageContextInfo::default());
            proto
        };
        assert_eq!(classify(&metadata), None);
        let key_share = {
            let mut proto = wa::Message::default();
            proto.sender_key_distribution_message = MessageField::some(Default::default());
            proto.message_context_info = MessageField::some(wa::MessageContextInfo::default());
            proto
        };
        assert_eq!(classify(&key_share), None);
    }
}
