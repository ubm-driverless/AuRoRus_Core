//! How a topic's values are made up, the names of their fields and their types,
//! learnt by looking on while serde takes a value apart. Bincode writes down
//! none of it, so recordings hold it next to the values: see
//! [`crate::debug_format`].

use serde::ser::{self, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;

/// How deep a [`Structure`] goes: what is nested deeper is
/// [`Mixed`](Structure::Mixed). Keeps its JSON within what `serde_json` reads.
const MAX_DEPTH: usize = 28;

/// How the values of a type are made up, as far as the values seen so far tell.
///
/// With it, a value can be read without its type: see
/// [`Sample::decode_with`](crate::debug_format::Sample::decode_with).
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(missing_docs)] // The numbers and such say it all.
pub enum Structure {
    /// Not seen yet, e.g. what is in a list that was always empty.
    #[default]
    Unknown,
    /// Not the same from one value to the next, or nested too deep. Whatever
    /// contains one can't be read without its type.
    Mixed,
    Bool,
    I8,
    I16,
    I32,
    I64,
    I128,
    U8,
    U16,
    U32,
    U64,
    U128,
    F32,
    F64,
    Char,
    String,
    Bytes,
    /// Nothing at all: `()`, a struct without fields, a variant without content.
    Unit,
    /// An `Option` of this.
    Option(Box<Structure>),
    /// Any number of these: a `Vec`, a set...
    List(Box<Structure>),
    /// Keys and values of these.
    Map(Box<Structure>, Box<Structure>),
    /// As many as there are here, without names. An array is one as well.
    Tuple(Vec<Structure>),
    /// A struct without names for its fields.
    TupleStruct {
        name: String,
        fields: Vec<Structure>,
    },
    /// A struct, with its fields in order.
    Struct {
        name: String,
        fields: Vec<Field>,
    },
    /// An enum, with those of its variants that were seen, by index.
    Enum {
        name: String,
        variants: BTreeMap<u32, Field>,
    },
}

/// Something with a name in a [`Structure`]: a struct's field, or an enum's
/// variant.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Field {
    /// What it is called.
    pub name: String,
    /// What it is. Of a variant, what it holds.
    pub structure: Structure,
}

impl Structure {
    /// Adds what `value` tells. Returns whether that was anything new.
    pub fn learn<T: Serialize + ?Sized>(&mut self, value: &T) -> bool {
        let mut is_new = false;
        // What can't be taken apart to the end can't be encoded either.
        let _ = value.serialize(Learner {
            node: self,
            is_new: &mut is_new,
            depth: 0,
        });
        is_new
    }
}

/// Follows one value through a [`Structure`]. Once that is complete, without
/// allocating anything: a recorder does this for every value.
struct Learner<'a> {
    node: &'a mut Structure,
    is_new: &'a mut bool,
    depth: usize,
}

impl<'a> Learner<'a> {
    /// `found` is what is here - if that isn't known, or known to vary.
    fn plain(self, found: Structure) -> Result<(), Failed> {
        self.settle(|node| *node == found, || found.clone());
        Ok(())
    }

    /// Makes the node what `make` returns if it is unknown, and mixed if it
    /// doesn't `fit`. Returns the node, unless it is mixed now.
    fn settle(
        self,
        fits: impl FnOnce(&Structure) -> bool,
        make: impl FnOnce() -> Structure,
    ) -> Option<Self> {
        match &mut *self.node {
            Structure::Mixed => return None,
            Structure::Unknown if self.depth < MAX_DEPTH => {
                *self.node = make();
                *self.is_new = true;
            }
            node if fits(node) => {}
            node => {
                *node = Structure::Mixed;
                *self.is_new = true;
                return None;
            }
        }
        Some(self)
    }

    fn child<'b>(node: &'b mut Structure, is_new: &'b mut bool, depth: usize) -> Learner<'b> {
        Learner {
            node,
            is_new,
            depth: depth + 1,
        }
    }

    fn sequence(self) -> Items<'a> {
        Items::new(self.settle(
            |node| matches!(node, Structure::List(_)),
            || Structure::List(Box::default()),
        ))
    }

    fn map(self) -> Items<'a> {
        Items::new(self.settle(
            |node| matches!(node, Structure::Map(..)),
            || Structure::Map(Box::default(), Box::default()),
        ))
    }

    fn tuple(self, len: usize) -> Items<'a> {
        Items::new(self.settle(
            |node| matches!(node, Structure::Tuple(items) if items.len() == len),
            || Structure::Tuple(vec![Structure::Unknown; len]),
        ))
    }

    fn tuple_struct(self, name: &str, len: usize) -> Items<'a> {
        Items::new(self.settle(
            |node| {
                matches!(node, Structure::TupleStruct { name: known, fields }
                    if known == name && fields.len() == len)
            },
            || Structure::TupleStruct {
                name: name.to_string(),
                fields: vec![Structure::Unknown; len],
            },
        ))
    }

    fn structure(self, name: &str) -> Items<'a> {
        let was_unknown = *self.node == Structure::Unknown;
        let mut items = Items::new(self.settle(
            |node| matches!(node, Structure::Struct { name: known, .. } if known == name),
            || Structure::Struct {
                name: name.to_string(),
                fields: Vec::new(),
            },
        ));
        items.is_first = was_unknown;
        items
    }

    /// What the variant `index` of the enum `name` holds.
    fn variant(self, name: &str, index: u32, variant: &str) -> Option<Learner<'a>> {
        let this = self.settle(
            |node| matches!(node, Structure::Enum { name: known, .. } if known == name),
            || Structure::Enum {
                name: name.to_string(),
                variants: BTreeMap::new(),
            },
        )?;
        let Structure::Enum { variants, .. } = this.node else {
            return None;
        };
        let is_new = this.is_new;
        let field = variants.entry(index).or_insert_with(|| {
            *is_new = true;
            Field {
                name: variant.to_string(),
                structure: Structure::Unknown,
            }
        });
        Some(Learner {
            node: &mut field.structure,
            is_new,
            depth: this.depth + 1,
        })
    }
}

/// Follows the parts of one value. Of a mixed one, there is nothing to follow.
struct Items<'a> {
    of: Option<Learner<'a>>,
    /// Which part is next.
    next: usize,
    /// Whether this is the first value of a struct, whose fields are yet to be
    /// found out.
    is_first: bool,
}

impl<'a> Items<'a> {
    fn new(of: Option<Learner<'a>>) -> Self {
        Self {
            of,
            next: 0,
            is_first: false,
        }
    }

    /// Has the next part, called `name` if it has a name, learnt.
    fn item<T: Serialize + ?Sized>(&mut self, name: Option<&str>, value: &T) -> Result<(), Failed> {
        let index = self.next;
        self.next += 1;
        let Some(of) = &mut self.of else {
            return Ok(());
        };
        if self.is_first
            && let Structure::Struct { fields, .. } = &mut *of.node
        {
            fields.push(Field {
                name: name.unwrap_or_default().to_string(),
                structure: Structure::Unknown,
            });
        }
        let node = match &mut *of.node {
            Structure::List(item) => Some(&mut **item),
            // Key, value, key, value...
            Structure::Map(key, _) if index.is_multiple_of(2) => Some(&mut **key),
            Structure::Map(_, value) => Some(&mut **value),
            Structure::Tuple(items) | Structure::TupleStruct { fields: items, .. } => {
                items.get_mut(index)
            }
            Structure::Struct { fields, .. } => fields
                .get_mut(index)
                .filter(|field| Some(field.name.as_str()) == name)
                .map(|field| &mut field.structure),
            _ => None,
        };
        match node {
            Some(node) => value.serialize(Learner::child(node, of.is_new, of.depth)),
            None => {
                self.give_up();
                Ok(())
            }
        }
    }

    fn give_up(&mut self) {
        if let Some(of) = self.of.take() {
            *of.node = Structure::Mixed;
            *of.is_new = true;
        }
    }

    /// Fields left out make a struct mixed as well.
    fn finish(mut self) -> Result<(), Failed> {
        let is_short = self.of.as_ref().is_some_and(|of| match &*of.node {
            Structure::Struct { fields, .. } => fields.len() != self.next,
            _ => false,
        });
        if is_short {
            self.give_up();
        }
        Ok(())
    }
}

/// Why a value couldn't be taken apart: its own `Serialize` said so.
#[derive(Debug)]
struct Failed(String);

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failed {}

impl ser::Error for Failed {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

macro_rules! plain {
    ($($method:ident: $type:ty => $found:ident,)*) => {
        $(#[inline]
        fn $method(self, _: $type) -> Result<(), Failed> {
            // Nearly always, and there may be millions of them in a value.
            if matches!(self.node, Structure::$found) {
                return Ok(());
            }
            self.plain(Structure::$found)
        })*
    };
}

impl<'a> Serializer for Learner<'a> {
    type Ok = ();
    type Error = Failed;
    type SerializeSeq = Items<'a>;
    type SerializeTuple = Items<'a>;
    type SerializeTupleStruct = Items<'a>;
    type SerializeTupleVariant = Items<'a>;
    type SerializeMap = Items<'a>;
    type SerializeStruct = Items<'a>;
    type SerializeStructVariant = Items<'a>;

    plain! {
        serialize_bool: bool => Bool,
        serialize_i8: i8 => I8,
        serialize_i16: i16 => I16,
        serialize_i32: i32 => I32,
        serialize_i64: i64 => I64,
        serialize_i128: i128 => I128,
        serialize_u8: u8 => U8,
        serialize_u16: u16 => U16,
        serialize_u32: u32 => U32,
        serialize_u64: u64 => U64,
        serialize_u128: u128 => U128,
        serialize_f32: f32 => F32,
        serialize_f64: f64 => F64,
        serialize_char: char => Char,
        serialize_str: &str => String,
        serialize_bytes: &[u8] => Bytes,
        serialize_unit_struct: &'static str => Unit,
    }

    fn serialize_unit(self) -> Result<(), Failed> {
        self.plain(Structure::Unit)
    }

    fn serialize_none(self) -> Result<(), Failed> {
        self.settle(
            |node| matches!(node, Structure::Option(_)),
            || Structure::Option(Box::default()),
        );
        Ok(())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), Failed> {
        let this = self.settle(
            |node| matches!(node, Structure::Option(_)),
            || Structure::Option(Box::default()),
        );
        match this {
            Some(Learner {
                node: Structure::Option(inner),
                is_new,
                depth,
            }) => value.serialize(Learner::child(inner, is_new, depth)),
            _ => Ok(()),
        }
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
    ) -> Result<(), Failed> {
        match self.variant(name, index, variant) {
            Some(content) => content.plain(Structure::Unit),
            None => Ok(()),
        }
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Failed> {
        self.tuple_struct(name, 1).item(None, value)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), Failed> {
        match self.variant(name, index, variant) {
            Some(content) => value.serialize(content),
            None => Ok(()),
        }
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Items<'a>, Failed> {
        Ok(self.sequence())
    }

    fn serialize_tuple(self, len: usize) -> Result<Items<'a>, Failed> {
        Ok(self.tuple(len))
    }

    fn serialize_tuple_struct(self, name: &'static str, len: usize) -> Result<Items<'a>, Failed> {
        Ok(self.tuple_struct(name, len))
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Items<'a>, Failed> {
        Ok(self
            .variant(name, index, variant)
            .map_or_else(|| Items::new(None), |content| content.tuple(len)))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Items<'a>, Failed> {
        Ok(self.map())
    }

    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Items<'a>, Failed> {
        Ok(self.structure(name))
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Items<'a>, Failed> {
        Ok(self
            .variant(name, index, variant)
            .map_or_else(|| Items::new(None), |content| content.structure(variant)))
    }

    /// As bincode says: some types are taken apart differently for people.
    fn is_human_readable(&self) -> bool {
        false
    }
}

macro_rules! unnamed_items {
    ($($trait:ident::$method:ident,)*) => {
        $(impl ser::$trait for Items<'_> {
            type Ok = ();
            type Error = Failed;

            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Failed> {
                self.item(None, value)
            }

            fn end(self) -> Result<(), Failed> {
                self.finish()
            }
        })*
    };
}

unnamed_items! {
    SerializeSeq::serialize_element,
    SerializeTuple::serialize_element,
    SerializeTupleStruct::serialize_field,
    SerializeTupleVariant::serialize_field,
}

macro_rules! named_items {
    ($($trait:ident,)*) => {
        $(impl ser::$trait for Items<'_> {
            type Ok = ();
            type Error = Failed;

            fn serialize_field<T: Serialize + ?Sized>(
                &mut self,
                name: &'static str,
                value: &T,
            ) -> Result<(), Failed> {
                self.item(Some(name), value)
            }

            fn end(self) -> Result<(), Failed> {
                self.finish()
            }
        })*
    };
}

named_items! {
    SerializeStruct,
    SerializeStructVariant,
}

impl ser::SerializeMap for Items<'_> {
    type Ok = ();
    type Error = Failed;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Failed> {
        self.item(None, key)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Failed> {
        self.item(None, value)
    }

    fn end(self) -> Result<(), Failed> {
        self.finish()
    }
}

/// A value read without its type: see
/// [`Sample::decode_with`](crate::debug_format::Sample::decode_with). The names
/// are in the [`Structure`] it was read with.
#[derive(Debug, Clone, PartialEq)]
#[allow(missing_docs)]
pub enum Value {
    Unit,
    Bool(bool),
    /// Any signed integer.
    Int(i128),
    /// Any unsigned integer.
    UInt(u128),
    F32(f32),
    F64(f64),
    Char(char),
    String(String),
    Bytes(Vec<u8>),
    /// An `Option`.
    Option(Option<Box<Value>>),
    /// A list, or the fields of a tuple or of a struct, in order.
    Items(Vec<Value>),
    /// Keys and values.
    Map(Vec<(Value, Value)>),
    /// The variant of this index, and what it holds.
    Variant(u32, Box<Value>),
}

/// Reads what bincode's standard configuration wrote.
pub(crate) struct Decoder<'a> {
    rest: &'a [u8],
}

impl<'a> Decoder<'a> {
    /// All of `payload`, as `structure` says it is made up.
    pub(crate) fn decode(payload: &'a [u8], structure: &Structure) -> Result<Value, String> {
        let mut decoder = Self { rest: payload };
        let value = decoder.value(structure)?;
        if decoder.rest.is_empty() {
            Ok(value)
        } else {
            Err(format!("{} bytes too many", decoder.rest.len()))
        }
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let (bytes, rest) = self
            .rest
            .split_at_checked(len)
            .ok_or("the value ends too early")?;
        self.rest = rest;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        Ok(self.bytes(N)?.try_into().expect("it is as long as asked"))
    }

    /// An integer: small ones in one byte, others after one saying how long.
    fn uint(&mut self) -> Result<u128, String> {
        let [first] = self.array()?;
        Ok(match first {
            251 => u16::from_le_bytes(self.array()?).into(),
            252 => u32::from_le_bytes(self.array()?).into(),
            253 => u64::from_le_bytes(self.array()?).into(),
            254 => u128::from_le_bytes(self.array()?),
            255 => return Err("not an integer".to_string()),
            small => small.into(),
        })
    }

    /// Signed ones alternate: 0, -1, 1, -2...
    fn int(&mut self) -> Result<i128, String> {
        let raw = self.uint()?;
        Ok((raw >> 1) as i128 ^ -((raw & 1) as i128))
    }

    fn len(&mut self) -> Result<usize, String> {
        usize::try_from(self.uint()?).map_err(|_| "too long".to_string())
    }

    fn text(&mut self, len: usize) -> Result<&'a str, String> {
        std::str::from_utf8(self.bytes(len)?).map_err(|err| err.to_string())
    }

    fn flag(&mut self) -> Result<bool, String> {
        match self.array()? {
            [0] => Ok(false),
            [1] => Ok(true),
            [other] => Err(format!("{other} is neither true nor false")),
        }
    }

    /// `len` times what `read` reads.
    fn repeat<T>(
        &mut self,
        len: usize,
        mut read: impl FnMut(&mut Self) -> Result<T, String>,
    ) -> Result<Vec<T>, String> {
        /// How many items that take no bytes are believed.
        const MAX_EMPTY: usize = 1 << 16;
        let mut items = Vec::new();
        for _ in 0..len {
            let before = self.rest.len();
            items.push(read(self)?);
            if self.rest.len() == before && len > MAX_EMPTY {
                return Err("too many empty items".to_string());
            }
        }
        Ok(items)
    }

    fn all<'s>(
        &mut self,
        structures: impl Iterator<Item = &'s Structure>,
    ) -> Result<Value, String> {
        structures
            .map(|structure| self.value(structure))
            .collect::<Result<_, _>>()
            .map(Value::Items)
    }

    fn value(&mut self, structure: &Structure) -> Result<Value, String> {
        Ok(match structure {
            Structure::Unknown => return Err("a part of it was never seen".to_string()),
            Structure::Mixed => {
                return Err("a part of it isn't always made up the same".to_string());
            }
            Structure::Unit => Value::Unit,
            Structure::Bool => Value::Bool(self.flag()?),
            Structure::I8 => Value::Int(i8::from_le_bytes(self.array()?).into()),
            Structure::I16 | Structure::I32 | Structure::I64 | Structure::I128 => {
                Value::Int(self.int()?)
            }
            Structure::U8 => Value::UInt(u8::from_le_bytes(self.array()?).into()),
            Structure::U16 | Structure::U32 | Structure::U64 | Structure::U128 => {
                Value::UInt(self.uint()?)
            }
            Structure::F32 => Value::F32(f32::from_le_bytes(self.array()?)),
            Structure::F64 => Value::F64(f64::from_le_bytes(self.array()?)),
            Structure::Char => {
                // In UTF-8, whose first byte tells how many there are.
                let len = match self.rest.first() {
                    Some(0xF0..) => 4,
                    Some(0xE0..) => 3,
                    Some(0xC0..) => 2,
                    _ => 1,
                };
                Value::Char(self.text(len)?.chars().next().ok_or("no character")?)
            }
            Structure::String => {
                let len = self.len()?;
                Value::String(self.text(len)?.to_string())
            }
            Structure::Bytes => {
                let len = self.len()?;
                Value::Bytes(self.bytes(len)?.to_vec())
            }
            Structure::Option(inner) => Value::Option(if self.flag()? {
                Some(Box::new(self.value(inner)?))
            } else {
                None
            }),
            Structure::List(item) => {
                let len = self.len()?;
                Value::Items(self.repeat(len, |decoder| decoder.value(item))?)
            }
            Structure::Map(key, value) => {
                let len = self.len()?;
                Value::Map(self.repeat(len, |decoder| {
                    Ok((decoder.value(key)?, decoder.value(value)?))
                })?)
            }
            Structure::Tuple(items) | Structure::TupleStruct { fields: items, .. } => {
                self.all(items.iter())?
            }
            Structure::Struct { fields, .. } => {
                self.all(fields.iter().map(|field| &field.structure))?
            }
            Structure::Enum { variants, .. } => {
                let index = u32::try_from(self.uint()?).map_err(|err| err.to_string())?;
                let variant = variants
                    .get(&index)
                    .ok_or_else(|| format!("variant {index} was never seen"))?;
                Value::Variant(index, Box::new(self.value(&variant.structure)?))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::debug_format::encode;
    use serde::Serialize;

    #[derive(Serialize)]
    struct Meters(f64);

    #[derive(Serialize)]
    enum Shape {
        Nothing,
        Round(Meters),
        Pair(i8, u16),
        Box { width: f32 },
    }

    #[derive(Serialize)]
    struct Everything {
        flag: bool,
        small: (i8, u8),
        signed: Vec<i64>,
        unsigned: Vec<u64>,
        huge: (i128, u128),
        text: (char, char, String),
        maybe: Option<u32>,
        shapes: Vec<Shape>,
        by_name: BTreeMap<String, [f32; 2]>,
        nothing: (),
    }

    fn everything() -> Everything {
        Everything {
            flag: true,
            small: (-128, 255),
            signed: vec![0, -1, 1, -126, 125, 40_000, i64::MIN, i64::MAX],
            unsigned: vec![0, 250, 251, 65_535, 65_536, u64::MAX],
            huge: (i128::MIN, u128::MAX),
            text: ('a', '€', "ciao".to_string()),
            maybe: Some(7),
            shapes: vec![
                Shape::Nothing,
                Shape::Round(Meters(f64::INFINITY)),
                Shape::Pair(-1, 300),
                Shape::Box { width: 0.5 },
            ],
            by_name: BTreeMap::from([("x".to_string(), [1.0, 2.0])]),
            nothing: (),
        }
    }

    #[test]
    fn a_value_is_read_without_its_type() {
        let mut structure = Structure::default();
        assert!(structure.learn(&everything()));
        assert!(!structure.learn(&everything()), "nothing new");

        let ints = |values: &[i128]| Value::Items(values.iter().map(|&v| Value::Int(v)).collect());
        let uints =
            |values: &[u128]| Value::Items(values.iter().map(|&v| Value::UInt(v)).collect());
        let expected = Value::Items(vec![
            Value::Bool(true),
            Value::Items(vec![Value::Int(-128), Value::UInt(255)]),
            ints(&[
                0,
                -1,
                1,
                -126,
                125,
                40_000,
                i64::MIN.into(),
                i64::MAX.into(),
            ]),
            uints(&[0, 250, 251, 65_535, 65_536, u64::MAX.into()]),
            Value::Items(vec![Value::Int(i128::MIN), Value::UInt(u128::MAX)]),
            Value::Items(vec![
                Value::Char('a'),
                Value::Char('€'),
                Value::String("ciao".to_string()),
            ]),
            Value::Option(Some(Box::new(Value::UInt(7)))),
            Value::Items(vec![
                Value::Variant(0, Box::new(Value::Unit)),
                Value::Variant(1, Box::new(Value::Items(vec![Value::F64(f64::INFINITY)]))),
                Value::Variant(
                    2,
                    Box::new(Value::Items(vec![Value::Int(-1), Value::UInt(300)])),
                ),
                Value::Variant(3, Box::new(Value::Items(vec![Value::F32(0.5)]))),
            ]),
            Value::Map(vec![(
                Value::String("x".to_string()),
                Value::Items(vec![Value::F32(1.0), Value::F32(2.0)]),
            )]),
            Value::Unit,
        ]);
        let payload = encode(&everything());
        assert_eq!(Decoder::decode(&payload, &structure), Ok(expected));
        for len in 0..payload.len() {
            assert!(Decoder::decode(&payload[..len], &structure).is_err());
        }

        let json = serde_json::to_string(&structure).unwrap();
        assert_eq!(serde_json::from_str::<Structure>(&json).unwrap(), structure);
    }

    #[test]
    fn what_was_empty_at_first_is_learnt_later() {
        let mut structure = Structure::default();
        assert!(structure.learn(&None::<Vec<u8>>));
        assert!(structure.learn(&Some(Vec::<u8>::new())));
        assert!(structure.learn(&Some(vec![1_u8])));
        let known = Structure::Option(Box::new(Structure::List(Box::new(Structure::U8))));
        assert_eq!(structure, known);
        assert!(!structure.learn(&None::<Vec<u8>>), "nothing is forgotten");
        assert_eq!(structure, known);
    }

    #[test]
    fn a_struct_that_leaves_fields_out_is_mixed() {
        #[derive(Serialize)]
        struct Sparse {
            always: u8,
            #[serde(skip_serializing_if = "Option::is_none")]
            maybe: Option<u8>,
        }
        let full = Sparse {
            always: 1,
            maybe: Some(2),
        };
        let short = Sparse {
            always: 1,
            maybe: None,
        };
        for (first, second) in [(&full, &short), (&short, &full)] {
            let mut structure = Structure::default();
            structure.learn(first);
            assert!(matches!(structure, Structure::Struct { .. }));
            assert!(structure.learn(second));
            assert_eq!(structure, Structure::Mixed);
            assert!(Decoder::decode(&encode(&full), &structure).is_err());
        }
    }

    #[test]
    fn however_deep_a_value_its_structure_can_be_read_back() {
        #[derive(Serialize)]
        enum Tree {
            Leaf,
            Node { child: Vec<Tree> },
        }
        let tree = (0..100).fold(Tree::Leaf, |tree, _| Tree::Node { child: vec![tree] });
        let mut structure = Structure::default();
        structure.learn(&tree);
        assert!(!structure.learn(&tree));
        let json = serde_json::to_string(&structure).unwrap();
        assert_eq!(serde_json::from_str::<Structure>(&json).unwrap(), structure);
    }
}
