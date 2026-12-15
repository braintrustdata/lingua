use super::generated::Question;
use super::{SystemOneRequest, TypeSafeEntry};
use crate::processing::adapters::serialize_payload;
use crate::processing::transform::{TransformError, parse_json};
use crate::serde_json::Value;
use bytes::Bytes;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

const MAX_EVIDENCE_PASSAGES: usize = 3;

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DecisionMode {
    #[default]
    Fast,
    Extended,
}

#[derive(Deserialize)]
pub struct QuestionOptions {
    #[serde(default)]
    pub mode: DecisionMode,
}

#[derive(Serialize)]
struct ExtendedQuestion {
    #[serde(flatten)]
    question: Question,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<DecisionMode>,
}

#[derive(Serialize)]
struct ExtendedRequest<'a> {
    model: String,
    state: &'a str,
    questions: IndexMap<String, ExtendedQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence_threshold: Option<f64>,
}

#[derive(Deserialize, Serialize)]
struct Passage {
    start: usize,
    end: usize,
    quote: String,
}

#[derive(Deserialize)]
struct ProviderEvidence {
    answers: IndexMap<String, Evidence>,
}

#[derive(Deserialize)]
struct Evidence {
    evidence: Option<Vec<Passage>>,
}

#[derive(Deserialize, Serialize)]
struct ClientResponse {
    answers: Vec<ClientAnswer>,
    #[serde(flatten)]
    metadata: Value,
}

#[derive(Deserialize, Serialize)]
struct ClientAnswer {
    #[serde(flatten)]
    answer: Value,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    evidence: Option<Vec<Passage>>,
}

pub struct DecisionEvidence {
    input: String,
    keys: Vec<Option<String>>,
}

impl DecisionEvidence {
    pub fn prepare(
        payload: &[u8],
        options: &[QuestionOptions],
        evidence_threshold: Option<f64>,
    ) -> Result<(Bytes, Self), TransformError> {
        let invalid = |s: &str| TransformError::FromUniversalFailed(s.to_owned());
        if evidence_threshold.is_some_and(|value| !(0.0..=1.0).contains(&value)) {
            return Err(invalid("evidence_threshold must be between 0 and 1"));
        }
        let SystemOneRequest {
            model,
            state,
            questions,
            assets,
        } = parse_json(payload)
            .map_err(|e| TransformError::DeserializationFailed(e.to_string()))?;
        let TypeSafeEntry::Text(input) = state else {
            return Err(invalid("extended mode requires a string input"));
        };
        if questions.len() != options.len() || !assets.is_empty() {
            return Err(invalid("extended mode requires text predicates"));
        }
        let mut keys = Vec::with_capacity(options.len());
        let mut extended_questions = IndexMap::with_capacity(options.len());
        for ((key, question), option) in questions.into_iter().zip(options) {
            if !matches!(
                &question,
                Question::Noul {
                    instructions: Some(TypeSafeEntry::Text(_)),
                    criteria: None
                }
            ) {
                return Err(invalid("extended mode requires text predicates"));
            }
            let extended = option.mode == DecisionMode::Extended;
            keys.push(extended.then(|| key.clone()));
            extended_questions.insert(
                key,
                ExtendedQuestion {
                    question,
                    mode: extended.then_some(option.mode),
                },
            );
        }
        let body = serialize_payload(&ExtendedRequest {
            model,
            state: &input,
            questions: extended_questions,
            evidence_threshold,
        })?;
        Ok((body, Self { input, keys }))
    }

    pub fn attach(self, raw: &[u8], converted: &[u8]) -> Result<Bytes, TransformError> {
        let invalid = |s: &str| TransformError::ToUniversalFailed(s.to_owned());
        let mut provider: ProviderEvidence =
            parse_json(raw).map_err(|_| invalid("invalid decision evidence"))?;
        let mut client: ClientResponse =
            parse_json(converted).map_err(|_| invalid("invalid converted answers"))?;
        if self.keys.len() != client.answers.len() {
            return Err(invalid("decision answer count mismatch"));
        }
        let mut passages = Vec::new();
        for (answer, key) in client.answers.iter_mut().zip(self.keys) {
            let Some(key) = key else { continue };
            let evidence = provider
                .answers
                .swap_remove(&key)
                .and_then(|answer| answer.evidence)
                .ok_or_else(|| invalid("missing evidence for extended predicate"))?;
            if evidence.len() > MAX_EVIDENCE_PASSAGES {
                return Err(invalid("too many passages for extended predicate"));
            }
            passages.extend(answer.evidence.insert(evidence).iter());
        }
        passages.sort_unstable_by_key(|passage| passage.start);
        let mut source = self.input.chars();
        let mut position = 0;
        for passage in passages {
            let advance = passage.start - position;
            if passage.start >= passage.end
                || source.by_ref().take(advance).count() != advance
                || passage.quote.chars().count() != passage.end - passage.start
                || !source
                    .clone()
                    .take(passage.end - passage.start)
                    .eq(passage.quote.chars())
            {
                return Err(invalid("decision evidence does not match the input"));
            }
            position = passage.start;
        }
        serialize_payload(&client)
    }
}
