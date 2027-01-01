//! OPACK, the format of the messages: Apple's own, like a small JSON in bytes.
//!
//! Apple doesn't document it. This follows what [pyatv](https://pyatv.dev/documentation/protocols/#opack) found
//! out, and what Apple's own reader does. Every Mac has that one, as `OPACKDecodeBytes` in the private framework
//! `CoreUtils`. What we don't use comes out as [`Value::Other`].

/// More than any message needs. A message comes from a stranger until the TV has shown who it is.
const DEEPEST: usize = 16;
const MOST_VALUES: usize = 4096;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value<'a> {
    Null,
    Bool(bool),
    Int(u64),
    Text(&'a str),
    Bytes(&'a [u8]),
    List(Vec<Self>),
    Map(Vec<(Self, Self)>),
    /// A UUID, a date, or a number with a sign or a fraction.
    Other,
}

impl<'a> Value<'a> {
    /// The value of a key in a map.
    pub(crate) fn get(&self, name: &str) -> Option<&Self> {
        let Self::Map(entries) = self else {
            return None;
        };
        let (_, value) = entries.iter().find(|(key, _)| *key == Value::Text(name))?;
        Some(value)
    }

    pub(crate) fn int(&self, name: &str) -> Option<u64> {
        match self.get(name)? {
            Self::Int(number) => Some(*number),
            _ => None,
        }
    }

    pub(crate) fn text(&self, name: &str) -> Option<&'a str> {
        match self.get(name)? {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn bytes(&self, name: &str) -> Option<&'a [u8]> {
        match self.get(name)? {
            Self::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }
}

/// `None` for anything odd. Bytes that are left over don't matter.
pub(crate) fn decode(bytes: &[u8]) -> Option<Value<'_>> {
    let mut reader = Reader {
        rest: bytes,
        seen: Vec::new(),
        values: 0,
    };
    reader.value(0)
}

struct Reader<'a> {
    rest: &'a [u8],
    /// What a pointer can point to: every value so far for which [`counts`] is true. One that was written out twice is
    /// here twice. That is how Apple's reader does it.
    ///
    /// They borrow from the message, so a thousand pointers to something long don't make a thousand copies.
    seen: Vec<Value<'a>>,
    values: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(length)?;
        self.rest = rest;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    /// Little-endian, of up to 8 bytes.
    fn number(&mut self, length: usize) -> Option<u64> {
        let mut bytes = [0; 8];
        bytes.get_mut(..length)?.copy_from_slice(self.take(length)?);
        Some(u64::from_le_bytes(bytes))
    }

    fn length(&mut self, bytes: usize) -> Option<usize> {
        self.number(bytes)?.try_into().ok()
    }

    fn text(&mut self, length: usize) -> Option<Value<'a>> {
        str::from_utf8(self.take(length)?).ok().map(Value::Text)
    }

    fn other(&mut self, length: usize) -> Option<Value<'a>> {
        self.take(length).map(|_| Value::Other)
    }

    /// The end of a list or a map that doesn't say how long it is.
    fn ended(&mut self) -> bool {
        let ended = self.rest.first() == Some(&0x03);
        if ended {
            self.rest = self.rest.get(1..).unwrap_or_default();
        }
        ended
    }

    fn value(&mut self, depth: usize) -> Option<Value<'a>> {
        self.values += 1;
        if depth > DEEPEST || self.values > MOST_VALUES {
            return None;
        }
        let kind = self.byte()?;
        let short = usize::from(kind & 0x0f);
        let value = match kind {
            0x01 => return Some(Value::Bool(true)),
            0x02 => return Some(Value::Bool(false)),
            0x04 => return Some(Value::Null),
            0x07 => return Some(Value::Other), // -1
            0xa0..=0xc0 => return self.seen.get(usize::from(kind - 0xa0)).cloned(),
            0xc1..=0xc4 => {
                let at = self.length(short)?;
                return self.seen.get(at).cloned();
            }
            0xd0..=0xdf => {
                let mut items = Vec::new();
                while if short == 0x0f {
                    !self.ended()
                } else {
                    items.len() < short
                } {
                    items.push(self.value(depth + 1)?);
                }
                return Some(Value::List(items));
            }
            0xe0..=0xef => {
                let mut entries = Vec::new();
                while if short == 0x0f {
                    !self.ended()
                } else {
                    entries.len() < short
                } {
                    entries.push((self.value(depth + 1)?, self.value(depth + 1)?));
                }
                return Some(Value::Map(entries));
            }

            0x08..=0x2f => Value::Int(u64::from(kind - 0x08)),
            0x05 | 0x34 => self.other(16)?,
            0x06 | 0x36 => self.other(8)?,
            0x35 => self.other(4)?,
            // They can have a sign. Nothing that we ask for has one, and -1 would come out as a very large number.
            0x30..=0x33 => Value::Int(self.number(1 << short)?),
            0x40..=0x60 => self.text(usize::from(kind - 0x40))?,
            0x61..=0x64 => {
                let length = self.length(1 << (short - 1))?;
                self.text(length)?
            }
            0x70..=0x90 => Value::Bytes(self.take(usize::from(kind - 0x70))?),
            0x91..=0x94 => {
                let length = self.length(1 << (short - 1))?;
                Value::Bytes(self.take(length)?)
            }
            _ => return None,
        };
        if counts(&value) {
            self.seen.push(value.clone());
        }
        Some(value)
    }
}

/// Whether a pointer to it would save anything: not to what fits into one byte, even when it was written with more.
/// Apple counts no data of a single byte either, but a text of one letter.
fn counts(value: &Value) -> bool {
    match value {
        Value::Int(number) => *number > 0x27,
        Value::Text(text) => !text.is_empty(),
        Value::Bytes(bytes) => bytes.len() > 1,
        Value::Other => true,
        Value::Null | Value::Bool(_) | Value::List(_) | Value::Map(_) => false,
    }
}

/// Without pointers, which are only there to save space. [`Value::Other`] is written as nothing.
pub(crate) fn encode(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write(value, &mut out);
    out
}

fn write(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null | Value::Other => out.push(0x04),
        Value::Bool(true) => out.push(0x01),
        Value::Bool(false) => out.push(0x02),
        Value::Int(number) => {
            let [a, b, c, d, e, f, g, h] = number.to_le_bytes();
            match *number {
                0..0x28 => out.push(a + 0x08),
                0x28..=0xff => out.extend([0x30, a]),
                0x100..=0xffff => out.extend([0x31, a, b]),
                0x1_0000..=0xffff_ffff => out.extend([0x32, a, b, c, d]),
                _ => out.extend([0x33, a, b, c, d, e, f, g, h]),
            }
        }
        Value::Text(text) => write_bytes((0x40, 0x61), text.as_bytes(), out),
        Value::Bytes(bytes) => write_bytes((0x70, 0x91), bytes, out),
        Value::List(items) => {
            write_many(0xd0, items.len(), out, |out| {
                items.iter().for_each(|item| write(item, out));
            });
        }
        Value::Map(entries) => {
            write_many(0xe0, entries.len(), out, |out| {
                for (key, value) in entries {
                    write(key, out);
                    write(value, out);
                }
            });
        }
    }
}

fn write_bytes((short, long): (u8, u8), bytes: &[u8], out: &mut Vec<u8>) {
    match (u8::try_from(bytes.len()), u16::try_from(bytes.len())) {
        (Ok(length @ 0..=0x20), _) => out.push(short + length),
        (Ok(length), _) => out.extend([long, length]),
        (_, Ok(length)) => {
            out.push(long + 1);
            out.extend(length.to_le_bytes());
        }
        // As long as the frame allows, which is less than this can say.
        _ => {
            out.push(long + 2);
            out.extend(u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
        }
    }
    out.extend(bytes);
}

fn write_many(kind: u8, count: usize, out: &mut Vec<u8>, inside: impl FnOnce(&mut Vec<u8>)) {
    match u8::try_from(count) {
        Ok(count @ 0..0x0f) => {
            out.push(kind + count);
            inside(out);
        }
        _ => {
            out.push(kind + 0x0f);
            inside(out);
            out.push(0x03);
        }
    }
}

/// A map with text for keys, which is what every message is.
pub(crate) fn map<'a, const N: usize>(entries: [(&'a str, Value<'a>); N]) -> Value<'a> {
    let entries = entries.map(|(key, value)| (Value::Text(key), value));
    Value::Map(entries.into())
}
