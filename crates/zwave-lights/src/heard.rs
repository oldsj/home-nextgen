//! What the radio program says, and only the part of it that matters for a light.
//!
//! It tells us about every device, and a lock's codes are among it. So nothing here can hold a text: what
//! comes in is a small number, yes or no, or one of the few [`WORDS`]. Everything else is skipped while
//! it is read. And no message can be printed, not even while somebody looks for a mistake.

use std::fmt;

use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// The words that are looked for.
const WORDS: &[&str] = &[
    "version",
    "result",
    "event",
    "driver",
    "controller",
    "node",
    "driver ready",
    "status changed",
    "node added",
    "node removed",
    "ready",
    "interview started",
    "alive",
    "dead",
    "value added",
    "value updated",
    "value removed",
    "currentValue",
    "targetValue",
];

/// One thing that it said.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Thing {
    /// It said nothing, or that it doesn't know.
    #[default]
    Nothing,
    Bool(bool),
    Number(u16),
    /// One of [`WORDS`].
    Word(&'static str),
    /// Whatever else. It isn't kept.
    Else,
}

impl<'de> Deserialize<'de> for Thing {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        from.deserialize_any(Look)
    }
}

struct Look;

impl<'de> Visitor<'de> for Look {
    type Value = Thing;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("anything")
    }

    fn visit_unit<E>(self) -> Result<Thing, E> {
        Ok(Thing::Nothing)
    }

    fn visit_bool<E>(self, it: bool) -> Result<Thing, E> {
        Ok(Thing::Bool(it))
    }

    fn visit_u64<E>(self, it: u64) -> Result<Thing, E> {
        Ok(u16::try_from(it).map_or(Thing::Else, Thing::Number))
    }

    fn visit_i64<E>(self, _: i64) -> Result<Thing, E> {
        Ok(Thing::Else)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Thing, E> {
        Ok(Thing::Else)
    }

    fn visit_str<E>(self, it: &str) -> Result<Thing, E> {
        let word = WORDS.iter().find(|word| **word == it);
        Ok(word.map_or(Thing::Else, |word| Thing::Word(word)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Thing, A::Error> {
        while list.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Thing::Else)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Thing, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Thing::Else)
    }
}

/// Any message.
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Message<'a> {
    pub r#type: Thing,
    pub min_schema_version: Thing,
    pub max_schema_version: Thing,
    /// The number that we gave the command which this answers.
    #[serde(borrow)]
    pub message_id: Option<&'a str>,
    pub success: Thing,
    pub result: Outcome,
    pub event: Event,
}

/// What came of a command.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct Outcome {
    /// What an order came to.
    pub result: Only,
    /// What a light answered.
    pub value: Thing,
    /// Everything there is, in the first answer.
    pub state: Option<World>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct World {
    pub controller: Only,
    pub nodes: Vec<Node>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Event {
    pub source: Thing,
    pub event: Thing,
    pub node_id: Thing,
    pub args: Value,
    pub status: Thing,
    pub node_state: Option<Node>,
    pub node: Option<Node>,
}

/// What a node says about itself. None of its values: what was remembered says nothing.
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Node {
    pub node_id: Thing,
    pub ready: Thing,
    pub is_controller_node: Thing,
    pub manufacturer_id: Thing,
    pub product_type: Thing,
    pub product_id: Thing,
    pub device_class: Option<DeviceClass>,
    pub endpoints: Vec<Endpoint>,
    pub values: Vec<Value>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct DeviceClass {
    pub generic: Only,
    pub specific: Only,
}

/// Something of which only one of these matters.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct Only {
    pub status: Thing,
    pub key: Thing,
    pub id: Thing,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Endpoint {
    pub command_classes: Vec<Only>,
}

/// A value of a node: which one it is, and only for a change also what it is now.
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Value {
    pub command_class: Thing,
    pub endpoint: Thing,
    pub property: Thing,
    pub new_value: Thing,
}

impl Value {
    /// Whether it is this one, of the device itself.
    pub fn is(&self, class: u16, property: &str) -> bool {
        self.command_class == Thing::Number(class)
            && self.endpoint == Thing::Number(0)
            && matches!(self.property, Thing::Word(word) if word == property)
    }
}
