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
//! Node 0 is the message itself. A `message` argument names a node after its own, so the list
//! holds no cycle, and a decoder can check it in one pass.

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

/// The kind of a text argument.
const TEXT: &str = "text";
/// The kind of a count argument.
const COUNT: &str = "count";
/// The kind of a size argument.
const SIZE: &str = "size";
/// The kind of an argument that is another message.
const MESSAGE: &str = "message";

/// `message` as the service sends it.
#[must_use]
pub fn encode(message: &Message) -> WireMessage {
    let mut nodes = Vec::new();
    push(message, &mut nodes);
    nodes
}

/// Appends `message` and the messages it nests to `nodes`, and returns the index of its node.
fn push(message: &Message, nodes: &mut WireMessage) -> usize {
    let index = nodes.len();
    nodes.push((message.id().to_owned(), Vec::new()));
    let mut args = Vec::with_capacity(message.args().len());
    for (name, value) in message.args() {
        let arg = match value {
            Arg::Text(text) => (name.to_string(), TEXT.to_owned(), text.clone(), 0),
            Arg::Count(count) => (name.to_string(), COUNT.to_owned(), String::new(), *count),
            Arg::Size(size) => (name.to_string(), SIZE.to_owned(), String::new(), *size),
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
/// an argument of an unknown kind, or names a node that is not after its own.
pub fn decode(wire: &WireMessage) -> Result<Message, Error> {
    if wire.len() > MAX_NODES {
        return Err(invalid(format!("a message holds more than {MAX_NODES} nodes")));
    }
    build(wire, 0)
}

/// The message of node `index`, with every node it names.
///
/// The recursion is bounded: each call is for a node after its caller's, and there are at most
/// [`MAX_NODES`] nodes.
fn build(wire: &WireMessage, index: usize) -> Result<Message, Error> {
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
                Arg::Message(Box::new(build(wire, child)?))
            }
            other => return Err(invalid(format!("an argument has the unknown kind {other:?}"))),
        };
        message = message.arg(name.clone(), value);
    }
    Ok(message)
}

/// An [`Error::InvalidArguments`] that says what is wrong with a message.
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

    #[test]
    fn an_unknown_kind_and_too_many_nodes_are_refused() {
        let unknown =
            vec![("a".to_owned(), vec![("x".to_owned(), "float".to_owned(), String::new(), 0)])];
        assert!(decode(&unknown).is_err());
        let many = vec![("a".to_owned(), Vec::new()); MAX_NODES.saturating_add(1)];
        assert!(decode(&many).is_err());
    }
}
