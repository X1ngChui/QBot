use std::collections::HashMap;

use qbot_core::{CallId, ItemSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AppendError, LoadError};
use crate::item::{Item, Meta, Outcome, ToolResult, Trim};

/// Append-only log of one run. [`Transcript::append`] is the only mutation path and enforces
/// every invariant, so a transcript that exists is always well-formed.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
    items: Vec<Item>,
    /// Every call issued, with the item that is its result once there is one.
    calls: HashMap<CallId, Option<ItemSeq>>,
    pending: Vec<CallId>,
    /// Lines left out at the start of chat items, by item index.
    trims: HashMap<usize, u32>,
}

impl PartialEq for Transcript {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
    }
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuild a transcript by replaying stored items through [`Transcript::append`].
    pub fn from_items(items: Vec<Item>) -> Result<Self, LoadError> {
        let mut transcript = Self::new();
        for (index, item) in items.into_iter().enumerate() {
            transcript.append(item).map_err(|source| LoadError {
                at: ItemSeq::new(u32::try_from(index).unwrap_or(u32::MAX)),
                source,
            })?;
        }
        Ok(transcript)
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Calls issued but not yet resolved, in issue order.
    pub fn pending(&self) -> &[CallId] {
        &self.pending
    }

    pub fn is_quiescent(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn append(&mut self, item: Item) -> Result<ItemSeq, AppendError> {
        let seq = ItemSeq::new(u32::try_from(self.items.len()).map_err(|_| AppendError::TooLong)?);
        match &item {
            Item::Assistant(turn) => {
                self.require_quiescent()?;
                if turn.parts().is_empty() {
                    return Err(AppendError::EmptyTurn);
                }
                let mut issued: Vec<CallId> = Vec::new();
                for call in turn.calls() {
                    if self.calls.contains_key(&call.id) || issued.contains(&call.id) {
                        return Err(AppendError::DuplicateCallId(call.id.clone()));
                    }
                    issued.push(call.id.clone());
                }
                for id in issued {
                    self.calls.insert(id.clone(), None);
                    self.pending.push(id);
                }
            }
            Item::ToolResult(result) => {
                let resolved = self
                    .calls
                    .get_mut(&result.call_id)
                    .ok_or_else(|| AppendError::UnknownCall(result.call_id.clone()))?;
                if resolved.is_some() {
                    return Err(AppendError::AlreadyResolved(result.call_id.clone()));
                }
                *resolved = Some(seq);
                self.pending.retain(|id| id != &result.call_id);
            }
            Item::Instruction(_) | Item::Chat(_) | Item::Summary(_) => self.require_quiescent()?,
            Item::Trim(trim) => {
                self.require_quiescent()?;
                self.validate_trim(trim)?;
                self.trims.insert(trim.item.index(), trim.lines);
            }
            Item::Meta(_) => {}
        }
        self.items.push(item);
        Ok(seq)
    }

    /// Resolve every pending call as interrupted and record how many there were. Deterministic,
    /// so an ended run never leaves a request without a result. Returns how many were closed.
    pub fn close_interrupted(&mut self) -> u32 {
        let pending = self.pending.clone();
        let count = u32::try_from(pending.len()).unwrap_or(u32::MAX);
        for call_id in pending {
            let result = ToolResult {
                call_id,
                outcome: Outcome::Interrupted,
                content: Vec::new(),
            };
            // Cannot fail: each id was pending and is resolved exactly once.
            let _ = self.append(Item::ToolResult(result));
        }
        if count > 0 {
            let _ = self.append(Item::Meta(Meta::CallsInterrupted {
                interrupted_calls: count,
            }));
        }
        count
    }

    fn require_quiescent(&self) -> Result<(), AppendError> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(AppendError::ItemsWhilePending {
                pending: self.pending.len(),
            })
        }
    }

    fn validate_trim(&self, trim: &Trim) -> Result<(), AppendError> {
        let Some(Item::Chat(batch)) = self.items.get(trim.item.index()) else {
            return Err(AppendError::BadTrim);
        };
        let before = self.trims.get(&trim.item.index()).copied().unwrap_or(0);
        if trim.lines <= before || trim.lines as usize > batch.lines().len() {
            return Err(AppendError::BadTrim);
        }
        Ok(())
    }

    /// Lines left out at the start of the chat item at `index`.
    pub(crate) fn trimmed(&self, index: usize) -> u32 {
        self.trims.get(&index).copied().unwrap_or(0)
    }

    /// The item holding the result of call `id`.
    pub(crate) fn result_seq(&self, id: &CallId) -> Option<ItemSeq> {
        self.calls.get(id).copied().flatten()
    }
}

impl Serialize for Transcript {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.items.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Transcript {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let items = Vec::<Item>::deserialize(deserializer)?;
        Transcript::from_items(items).map_err(serde::de::Error::custom)
    }
}
