//! Read-only logical presentation. A plan never grants current native authority.
use crate::conversation::{ContextView, Role, Turn};
use crate::conversation_feedback::FeedbackDescription;
use crate::storage::{Uuid, MAX_ITEMS};
use anyhow::{ensure, Result};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) mod writer_draft;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use writer_draft::stock_draft_matches;
pub(crate) use writer_draft::writer_draft_text;

pub(crate) const CONVERSATION_TITLE: &str = "ReMarkableBuddies";

/// A paragraph break on the tablet is one Return, regardless of the provider's line endings.
pub(crate) fn normalize_line_endings(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentationIdentity {
    /// Already validated historical binding supplied by the domain owner.
    Persisted {
        conversation: Uuid,
        document: Uuid,
        page: Uuid,
    },
    Unbound,
    Legacy,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    pub header_end: f32,
    pub input_end: f32,
    pub status_end: f32,
}
impl Default for Geometry {
    fn default() -> Self {
        Self {
            header_end: 0.08,
            input_end: 0.20,
            status_end: 0.25,
        }
    }
}
#[derive(Debug)]
pub struct Exchange<'a> {
    pub id: Uuid,
    /// Original chronological order within the exchange, never a new ledger.
    pub turns: Vec<&'a Turn>,
}
#[derive(Debug)]
pub struct AboutEntry<'a> {
    pub turn: Uuid,
    pub target: &'a crate::conversation::target::RecordRef,
    pub text: &'a str,
}
#[derive(Debug)]
pub struct PagePlan<'a> {
    pub conversation: Uuid,
    pub document: Uuid,
    pub page: Uuid,
    pub title: &'static str,
    pub draft: &'a str,
    pub header: Region,
    pub input: Region,
    pub status: Region,
    pub history: Region,
    /// Newest exchange first. Full original text and source links stay borrowed.
    pub exchanges: Vec<Exchange<'a>>,
    pub about: Vec<AboutEntry<'a>>,
}
/// One explicit historical description linked to an original exchange and turn.
/// The page retains original borrowed content; this is not an inserted error
/// turn, live status, presentation acknowledgment or current native authority.
#[derive(Debug)]
pub struct HistoricalFeedbackPlan<'a> {
    pub page: PagePlan<'a>,
    pub exchange: Uuid,
    pub description: FeedbackDescription,
}
/// Read-only About metadata projection, including unbound retained-source
/// previews. This carries neither a presentation binding nor native authority.
pub(crate) fn about_entries(
    conversation: Uuid,
    context: &ContextView,
) -> Result<Vec<AboutEntry<'_>>> {
    ensure!(
        !conversation.is_nil()
            && context.turns.len() <= MAX_ITEMS
            && context
                .turns
                .iter()
                .all(|turn| turn.conversation == conversation),
        "foreign or oversized About context"
    );
    let mut about = Vec::new();
    let mut used_turns = BTreeSet::new();
    for used in &context.target_uses {
        used.validate()?;
        ensure!(
            used.conversation == conversation && used_turns.insert(used.turn),
            "foreign or duplicate target use"
        );
        let user = context
            .turns
            .iter()
            .find(|turn| turn.id == used.turn && turn.role == Role::User)
            .ok_or_else(|| anyhow::anyhow!("target About user absent"))?;
        let Some(text) = used.about.as_deref() else {
            continue;
        };
        let inline = context
            .turns
            .iter()
            .filter(|turn| turn.exchange == user.exchange && turn.role == Role::Assistant)
            .any(|turn| {
                used.inline_body_sha256.as_ref().is_some_and(|expected| {
                    turn.text.as_deref().is_some_and(|body| {
                        crate::storage::digest(body.as_bytes()) == *expected
                            && ((turn.mode == crate::conversation::Mode::Reader
                                && body.starts_with(&format!("{text}\n")))
                                || (turn.mode == crate::conversation::Mode::Writer
                                    && turn.outcome == crate::conversation::Outcome::Generated
                                    && crate::writer::regional_body_has_about(body, text)))
                    })
                })
            });
        if !inline {
            about.push(AboutEntry {
                turn: user.id,
                target: used
                    .target
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("About target reference absent"))?,
                text,
            });
        }
    }
    Ok(about)
}

/// Project an already validated domain context. No pixel/OCR/cache/device inputs,
/// I/O, model calls, draft changes or native operations exist in this interface.
/// The caller retains responsibility for About interpretation and current binding
/// admission. Full history is logical content; native overflow/scroll/focus/edit
/// capability and transactional region rendering remain integration gates.
pub fn plan<'a>(
    identity: PresentationIdentity,
    context: &'a ContextView,
    draft: &'a str,
    geometry: Geometry,
) -> Result<PagePlan<'a>> {
    let PresentationIdentity::Persisted {
        conversation,
        document,
        page,
    } = identity
    else {
        anyhow::bail!("presentation identity unavailable");
    };
    ensure!(
        !conversation.is_nil() && !document.is_nil() && !page.is_nil(),
        "nil presentation identity"
    );
    let Geometry {
        header_end,
        input_end,
        status_end,
    } = geometry;
    ensure!(
        header_end.is_finite()
            && input_end.is_finite()
            && status_end.is_finite()
            && 0.0 < header_end
            && header_end < input_end
            && input_end < status_end
            && status_end < 1.0,
        "invalid normalized regions"
    );
    ensure!(
        context.turns.len() <= MAX_ITEMS,
        "presentation turn bound exceeded"
    );
    let mut ids = BTreeSet::new();
    let mut previous = None;
    let mut exchanges: BTreeMap<Uuid, Vec<&Turn>> = BTreeMap::new();
    for turn in &context.turns {
        ensure!(
            turn.conversation == conversation && !turn.id.is_nil() && !turn.exchange.is_nil(),
            "foreign or nil turn identity"
        );
        ensure!(
            ids.insert(turn.id) && previous.is_none_or(|sequence| sequence < turn.sequence),
            "duplicate or nonchronological turn"
        );
        ensure!(
            turn.sources.iter().all(|id| !id.is_nil())
                && turn.sources.iter().copied().collect::<BTreeSet<_>>().len()
                    == turn.sources.len(),
            "invalid original source references"
        );
        previous = Some(turn.sequence);
        if matches!(turn.outcome, crate::conversation::Outcome::AwaitingPage {
            document: answer_document, page: answer_page, ..
        } if (answer_document, answer_page) != (document, page))
        {
            continue;
        }
        let exchange = exchanges.entry(turn.exchange).or_default();
        ensure!(
            !exchange.is_empty() || turn.role == Role::User,
            "exchange starts without original user"
        );
        exchange.push(turn);
    }
    let mut exchanges: Vec<_> = exchanges
        .into_iter()
        .map(|(id, turns)| Exchange { id, turns })
        .collect();
    // An answer arriving late does not change when its exchange started.
    exchanges.sort_by_key(|exchange| {
        std::cmp::Reverse(exchange.turns.first().expect("nonempty exchange").sequence)
    });
    let about = about_entries(conversation, context)?;
    let region = |start, end| Region {
        x: 0.0,
        y: start,
        width: 1.0,
        height: end - start,
    };
    Ok(PagePlan {
        conversation,
        document,
        page,
        title: CONVERSATION_TITLE,
        draft,
        header: region(0.0, header_end),
        input: region(header_end, input_end),
        status: region(input_end, status_end),
        history: region(status_end, 1.0),
        exchanges,
        about,
    })
}
