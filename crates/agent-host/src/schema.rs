//! Checks messages against the pinned ACP v2 schema.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use jsonschema::Validator;
use serde_json::{Value, json};

const PINNED: &str = include_str!(concat!(env!("OUT_DIR"), "/acp-v2.json"));
const MAX_PROBLEMS: usize = 5;
const MAX_PROBLEM_LENGTH: usize = 300;

/// The side that handles a method. It is the key of the method list in the schema.
#[derive(Clone, Copy, Debug)]
pub enum Handler {
    Agent,
    Client,
}

/// The part of a method that a message carries. It is a key of the method in the schema.
#[derive(Clone, Copy, Debug)]
pub enum Part {
    Request,
    Result,
    Notification,
}

pub struct Schema {
    methods: Value,
    types: Value,
    validators: Mutex<HashMap<String, Arc<Validator>>>,
}

impl Schema {
    pub fn pinned() -> Self {
        let mut pinned: Value =
            serde_json::from_str(PINNED).expect("the build script writes valid JSON");
        Self {
            methods: pinned["methods"].take(),
            types: pinned["types"].take(),
            validators: Mutex::default(),
        }
    }

    /// Returns the places where `value` breaks the schema. An extension method has no schema.
    pub fn problems(
        &self,
        handler: Handler,
        method: &str,
        part: Part,
        value: &Value,
    ) -> Vec<String> {
        if method.starts_with('_') {
            return Vec::new();
        }
        let Some(reference) = self.type_reference(handler, method, part) else {
            return vec![format!("{method} is not a {} of ACP v2", part.key())];
        };

        self.validator(reference)
            .iter_errors(value)
            .take(MAX_PROBLEMS)
            .map(|error| {
                let problem = format!("{}: {error}", error.instance_path());
                problem.chars().take(MAX_PROBLEM_LENGTH).collect()
            })
            .collect()
    }

    fn type_reference(&self, handler: Handler, method: &str, part: Part) -> Option<&str> {
        let group = if method.starts_with("$/") {
            "protocol"
        } else {
            handler.key()
        };
        self.methods[group][method][part.key()].as_str()
    }

    fn validator(&self, reference: &str) -> Arc<Validator> {
        let mut validators = self
            .validators
            .lock()
            .expect("no code panics while it holds the validators");
        validators
            .entry(reference.to_owned())
            .or_insert_with(|| {
                let schema = json!({ "$ref": reference, "$defs": self.types });
                Arc::new(jsonschema::validator_for(&schema).expect("the pinned schema is valid"))
            })
            .clone()
    }
}

impl Handler {
    pub fn other(self) -> Self {
        match self {
            Self::Agent => Self::Client,
            Self::Client => Self::Agent,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Client => "client",
        }
    }
}

impl Part {
    fn key(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Result => "result",
            Self::Notification => "notification",
        }
    }
}
