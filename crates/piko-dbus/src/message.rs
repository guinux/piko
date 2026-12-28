//! A [`Message`] on the wire: a flat list of nodes, because a D-Bus type cannot nest itself.
//!
//! The wire type is `a(sa(ssst))`. Each node is a message: its identifier, then its arguments.
//! Each argument is its name, its kind, a text and a number. The kind says which of the two
//! holds the value:
//!
//! | kind      | value                                         |
//! |-----------|-----------------------------------------------|
//! | `text`    | the text                                      |
//! | `count`   | the number                                    |
//! | `size`    | the number, in bytes                          |
//! | `message` | the number: the index of another node         |
//!
//! Node 0 is the message itself. A `message` argument names a node after its own, and no node
//! is named twice. So the list is a tree: it holds no cycle, and a decoder builds each node
//! once.
//!
//! A message holds at most [`MAX_NODES`] nodes. The encoder writes the nodes depth first, in the
//! order of the arguments, and a nested message past the bound becomes the text [`CUT`]. So a
//! long list keeps its first items and ends with that mark, and a peer can always decode what
//! the encoder sends.

use std::borrow::Cow;

use piko_i18n::{Arg, Message};

use crate::Error;

/// A message as the service sends it. See the module documentation.
pub type WireMessage = Vec<WireNode>;

/// One node of a [`WireMessage`]: an identifier and its arguments.
pub type WireNode = (String, Vec<WireArg>);

/// One argument of a [`WireNode`]: its name, its kind, a text and a number.
pub type WireArg = (String, String, String, u64);

/// The most nodes one message can hold.
///
/// A message from a library nests a few levels deep, and a list nests one level per item. A
/// decoder refuses more, so a hostile peer cannot make it build a large tree.
pub const MAX_NODES: usize = 256;

/// The text that stands for the nested messages past [`MAX_NODES`].
pub const CUT: &str = "…";

const TEXT: &str = "text";
const COUNT: &str = "count";
const SIZE: &str = "size";
const MESSAGE: &str = "message";

/// `text` as a D-Bus string can hold it: each NUL character becomes U+FFFD, the character that
/// already stands for a byte that is not UTF-8.
///
/// zbus sends a string with a NUL, and the bus then closes the connection of the sender. So one NUL
/// in the output of a scriptlet would take the service off the bus in the middle of a commit. Every
/// text that a program printed or that a file holds goes through this before it is sent.
#[must_use]
pub fn without_nul(text: &str) -> Cow<'_, str> {
    if text.contains('\0') {
        Cow::Owned(text.replace('\0', "\u{fffd}"))
    } else {
        Cow::Borrowed(text)
    }
}

/// `message` as the service sends it, cut at [`MAX_NODES`] nodes.
#[must_use]
pub fn encode(message: &Message) -> WireMessage {
    let mut nodes = Vec::new();
    push(message, &mut nodes);
    nodes
}

/// Appends `message` and the messages it nests to `nodes`, and returns the index of its node.
/// A nested message that finds `nodes` full becomes the text [`CUT`], so `nodes` never holds
/// more than [`MAX_NODES`].
fn push(message: &Message, nodes: &mut WireMessage) -> usize {
    let index = nodes.len();
    nodes.push((message.id().to_owned(), Vec::new()));
    let mut args = Vec::with_capacity(message.args().len());
    for (name, value) in message.args() {
        let arg = match value {
            Arg::Text(text) => {
                (name.to_string(), TEXT.to_owned(), without_nul(text).into_owned(), 0)
            }
            Arg::Count(count) => (name.to_string(), COUNT.to_owned(), String::new(), *count),
            Arg::Size(size) => (name.to_string(), SIZE.to_owned(), String::new(), *size),
            Arg::Message(_) if nodes.len() >= MAX_NODES => {
                (name.to_string(), TEXT.to_owned(), CUT.to_owned(), 0)
            }
            Arg::Message(nested) => {
                let child = push(nested, nodes);
                let child = u64::try_from(child).unwrap_or(u64::MAX);
                (name.to_string(), MESSAGE.to_owned(), String::new(), child)
            }
        };
        args.push(arg);
    }
    if let Some(node) = nodes.get_mut(index) {
        node.1 = args;
    }
    index
}

/// The message `wire` holds.
///
/// # Errors
///
/// [`Error::InvalidArguments`] when `wire` is empty, holds more than [`MAX_NODES`] nodes, has
/// an argument of an unknown kind, names a node that is not after its own, or names a node a
/// second time.
pub fn decode(wire: &WireMessage) -> Result<Message, Error> {
    if wire.len() > MAX_NODES {
        return Err(invalid(format!("a message holds more than {MAX_NODES} nodes")));
    }
    let mut named = vec![false; wire.len()];
    build(wire, 0, &mut named)
}

/// The message of node `index`, with every node it names. `named` marks each node an argument
/// has named so far.
///
/// The work is bounded. Each call is for a node after its caller's, so the depth is at most
/// [`MAX_NODES`]. Each node is built once, because a node named twice is refused: a list where
/// each node named the next one twice would otherwise build 2^255 messages.
fn build(wire: &WireMessage, index: usize, named: &mut [bool]) -> Result<Message, Error> {
    let Some((id, args)) = wire.get(index) else {
        return Err(invalid(format!("a message names node {index}, which does not exist")));
    };
    let mut message = Message::new(id.clone());
    for (name, kind, text, number) in args {
        let value = match kind.as_str() {
            TEXT => Arg::Text(text.clone()),
            COUNT => Arg::Count(*number),
            SIZE => Arg::Size(*number),
            MESSAGE => {
                let child = usize::try_from(*number).unwrap_or(usize::MAX);
                if child <= index {
                    return Err(invalid(format!(
                        "node {index} names node {child}, which is not after it"
                    )));
                }
                match named.get_mut(child) {
                    Some(true) => {
                        return Err(invalid(format!("node {child} is named twice")));
                    }
                    Some(seen) => *seen = true,
                    None => {
                        return Err(invalid(format!(
                            "a message names node {child}, which does not exist"
                        )));
                    }
                }
                Arg::Message(Box::new(build(wire, child, named)?))
            }
            other => return Err(invalid(format!("an argument has the unknown kind {other:?}"))),
        };
        message = message.arg(name.clone(), value);
    }
    Ok(message)
}

fn invalid(detail: String) -> Error {
    Error::InvalidArguments(detail)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    #[test]
    fn a_message_comes_back_as_it_was_sent() {
        let reason = Message::new("reason").arg("path", "/var/lib/pacman");
        let message = Message::new("outer")
            .arg("package", "foo")
            .arg("count", 3usize)
            .arg("size", Arg::Size(1024))
            .arg("reason", reason)
            .arg("list", Arg::list([Message::new("a"), Message::new("b")], "join"));
        assert_eq!(decode(&encode(&message)).unwrap(), message);
    }

    /// A bus closes the connection that sends it a NUL, so none leaves the encoder.
    #[test]
    fn a_nul_never_reaches_the_bus() {
        assert_eq!(without_nul("plain"), "plain");
        assert_eq!(without_nul("a\0b\0"), "a\u{fffd}b\u{fffd}");
        let nested = Message::new("inner").arg("line", "a\0b");
        let wire = encode(&Message::new("outer").arg("text", "\0").arg("nested", nested));
        let texts = wire.iter().flat_map(|(_, args)| args).map(|(_, _, text, _)| text);
        assert!(texts.into_iter().all(|text| !text.contains('\0')), "{wire:?}");
    }

    /// A node that names itself, or one before it, would make a decoder loop.
    #[test]
    fn a_node_that_names_an_earlier_one_is_refused() {
        let looping =
            vec![("a".to_owned(), vec![("x".to_owned(), MESSAGE.to_owned(), String::new(), 0)])];
        assert!(decode(&looping).is_err());
        let missing =
            vec![("a".to_owned(), vec![("x".to_owned(), MESSAGE.to_owned(), String::new(), 7)])];
        assert!(decode(&missing).is_err());
        assert!(decode(&Vec::new()).is_err());
    }

    /// A node named twice would be built twice, and a chain of them would double the work at
    /// each node.
    #[test]
    fn a_node_named_twice_is_refused() {
        let arg = |child: u64| ("x".to_owned(), MESSAGE.to_owned(), String::new(), child);
        let twice = vec![("a".to_owned(), vec![arg(1), arg(1)]), ("b".to_owned(), Vec::new())];
        assert!(decode(&twice).is_err());
        let by_two = vec![
            ("a".to_owned(), vec![arg(1), arg(2)]),
            ("b".to_owned(), vec![arg(2)]),
            ("c".to_owned(), Vec::new()),
        ];
        assert!(decode(&by_two).is_err());
        let doubling: WireMessage = (0..MAX_NODES)
            .map(|index| {
                let next = u64::try_from(index).unwrap().saturating_add(1);
                let args = if index.saturating_add(1) < MAX_NODES {
                    vec![arg(next), arg(next)]
                } else {
                    Vec::new()
                };
                (format!("n{index}"), args)
            })
            .collect();
        assert!(decode(&doubling).is_err());
    }

    /// A message past the bound is cut, and the peer decodes what is left: the first items of a
    /// long list, then the mark.
    #[test]
    fn a_message_past_the_bound_is_cut_and_still_decodes() {
        let items = (0..MAX_NODES).map(|index| Message::new("item").arg("index", index));
        let message = Message::new("outer").arg("list", Arg::list(items, "join"));
        let wire = encode(&message);
        assert_eq!(wire.len(), MAX_NODES);
        let decoded = decode(&wire).unwrap();
        assert_ne!(decoded, message);

        let mut list = arg(&decoded, "list");
        let mut heads = Vec::new();
        while let Some(Arg::Message(join)) = list {
            heads.push(arg(join, "head").cloned());
            list = arg(join, "tail");
        }
        assert_eq!(list, Some(&Arg::Text(CUT.to_owned())));
        let first = Arg::from(Message::new("item").arg("index", 0usize));
        assert_eq!(heads.first(), Some(&Some(first)));
        assert!(heads.len() > 100, "{} items are left", heads.len());
    }

    fn arg<'a>(message: &'a Message, name: &str) -> Option<&'a Arg> {
        message.args().iter().find(|(each, _)| each == name).map(|(_, value)| value)
    }

    #[test]
    fn an_unknown_kind_and_too_many_nodes_are_refused() {
        let unknown =
            vec![("a".to_owned(), vec![("x".to_owned(), "float".to_owned(), String::new(), 0)])];
        assert!(decode(&unknown).is_err());
        let many = vec![("a".to_owned(), Vec::new()); MAX_NODES.saturating_add(1)];
        assert!(decode(&many).is_err());
    }
}
