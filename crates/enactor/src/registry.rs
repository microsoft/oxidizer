// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Names that find actors in an actor system.

use std::any::{Any, TypeId};
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Mutex, MutexGuard};

use crate::{ActorRef, Message, NameTakenError};

/// The name of an actor in the registry of an [`ActorSystem`](crate::ActorSystem).
///
/// The message type of the actor is part of the name, so each message type has
/// its own set of names. A lookup with a `Name<M>` can only find an actor that
/// takes `M`, so it returns an [`ActorRef<M>`] with no type check at run time.
///
/// # Examples
///
/// ```
/// use enactor::Name;
///
/// // A fixed name can be a constant.
/// const INDEXER: Name<String> = Name::from_static("indexer");
/// // A name can also come from text that the program builds.
/// let shard: Name<String> = Name::new(format!("indexer-{}", 3));
///
/// assert_eq!((INDEXER.as_str(), shard.as_str()), ("indexer", "indexer-3"));
/// ```
pub struct Name<M> {
    text: Cow<'static, str>,
    message: PhantomData<fn() -> M>,
}

impl<M> Name<M> {
    /// Creates a name from text.
    #[must_use]
    pub fn new(text: impl Into<Cow<'static, str>>) -> Self {
        Self {
            text: text.into(),
            message: PhantomData,
        }
    }

    /// Creates a name from static text, so that you can declare it as a constant.
    #[must_use]
    pub const fn from_static(text: &'static str) -> Self {
        Self {
            text: Cow::Borrowed(text),
            message: PhantomData,
        }
    }

    /// Returns the text of the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl<M> AsRef<str> for Name<M> {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

impl<M> Clone for Name<M> {
    fn clone(&self) -> Self {
        Self {
            text: self.text.clone(),
            message: PhantomData,
        }
    }
}

impl<M> fmt::Debug for Name<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Name").field(&self.text).finish()
    }
}

impl<M> fmt::Display for Name<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// The registered actors of one message type, by name.
type NamesOf<M> = HashMap<Cow<'static, str>, ActorRef<M>>;

/// The names of one message type, with the type erased.
trait Names: Send {
    /// Drops every entry whose actor no longer takes messages.
    fn prune(&mut self);

    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    #[cfg(test)]
    fn len(&self) -> usize;
}

impl<M: Message> Names for NamesOf<M> {
    fn prune(&mut self) {
        self.retain(|_, actor| !actor.is_closed());
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        HashMap::len(self)
    }
}

/// The registered actors of one actor system.
///
/// An entry belongs to its actor while the actor takes messages. After a stop
/// or drain request, or when the actor ends, lookups skip the entry, a new
/// actor can take the name, and the next registration drops the entry.
///
/// Spawns and sends never use the registry. Only registration and lookup take
/// its lock, so the lock is not on a hot path.
#[derive(Default)]
pub(crate) struct Registry {
    types: Mutex<HashMap<TypeId, Box<dyn Names>>>,
}

impl Registry {
    pub(crate) fn insert<M: Message>(&self, name: Name<M>, actor: ActorRef<M>) -> Result<(), NameTakenError> {
        let mut types = self.lock();
        for names in types.values_mut() {
            names.prune();
        }

        let names = types
            .entry(TypeId::of::<M>())
            .or_insert_with(|| Box::new(NamesOf::<M>::new()))
            .as_any_mut()
            .downcast_mut::<NamesOf<M>>()
            .expect("the map of a message type holds handles of that type");

        // The loop above dropped closed entries, so a held name belongs to an open actor.
        match names.entry(name.text) {
            Entry::Occupied(held) => Err(NameTakenError::new(held.key().clone())),
            Entry::Vacant(slot) => {
                slot.insert(actor);
                Ok(())
            }
        }
    }

    pub(crate) fn get<M: Message>(&self, name: &Name<M>) -> Option<ActorRef<M>> {
        let types = self.lock();
        let names = types
            .get(&TypeId::of::<M>())?
            .as_any()
            .downcast_ref::<NamesOf<M>>()
            .expect("the map of a message type holds handles of that type");

        names.get(name.as_str()).filter(|actor| !actor.is_closed()).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<TypeId, Box<dyn Names>>> {
        self.types
            .lock()
            .expect("no code panics while it holds the registry lock, so the lock is never poisoned")
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().values().map(|names| names.len()).sum()
    }
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::{Name, Registry};
    use crate::actor::{ActorId, ActorRef};
    use crate::inbox::{Channel, Control};

    /// Returns an open handle and the receivers that keep its mailbox open.
    fn open_actor<M: crate::Message>() -> (ActorRef<M>, impl Sized) {
        let (message_tx, message_rx) = Channel::<M>::bounded(1);
        let (control_tx, control_rx) = Channel::<Control>::unbounded();
        (ActorRef::new(ActorId::next(), message_tx, control_tx), (message_rx, control_rx))
    }

    #[test]
    fn name_shows_its_text() {
        let name: Name<u8> = Name::new(String::from("logger"));
        let copy = name.clone();

        assert_eq!(
            (name.as_str(), copy.as_ref(), copy.to_string(), format!("{name:?}")),
            ("logger", "logger", "logger".to_owned(), r#"Name("logger")"#.to_owned())
        );
    }

    #[test]
    fn lookup_returns_the_registered_actor() {
        let registry = Registry::default();
        let (actor, _open) = open_actor::<u8>();

        registry.insert(Name::from_static("a"), actor.clone()).unwrap();

        assert_eq!(registry.get(&Name::<u8>::from_static("a")), Some(actor));
    }

    #[test]
    fn lookup_misses_unknown_names_and_types() {
        let registry = Registry::default();
        let (actor, _open) = open_actor::<u8>();
        registry.insert(Name::from_static("a"), actor).unwrap();

        let misses = (
            registry.get(&Name::<u8>::from_static("b")),
            registry.get(&Name::<u16>::from_static("a")),
        );

        assert_eq!(misses, (None, None));
    }

    #[test]
    fn insert_rejects_a_name_that_an_open_actor_holds() {
        let registry = Registry::default();
        let (first, _first_open) = open_actor::<u8>();
        let (second, _second_open) = open_actor::<u8>();
        registry.insert(Name::from_static("a"), first).unwrap();

        let error = registry.insert(Name::from_static("a"), second).unwrap_err();

        assert_eq!(error.name(), "a");
    }

    #[test]
    fn closed_actor_gives_up_its_name() {
        let registry = Registry::default();
        let (first, first_open) = open_actor::<u8>();
        let (second, _second_open) = open_actor::<u8>();
        registry.insert(Name::from_static("a"), first).unwrap();
        drop(first_open);

        let skipped = registry.get(&Name::<u8>::from_static("a"));
        registry.insert(Name::from_static("a"), second.clone()).unwrap();

        assert_eq!((skipped, registry.get(&Name::<u8>::from_static("a"))), (None, Some(second)));
    }

    #[test]
    fn insert_drops_closed_entries_of_every_type() {
        let registry = Registry::default();
        let (closed, closed_open) = open_actor::<u8>();
        let (open, _open) = open_actor::<u16>();
        registry.insert(Name::from_static("closed"), closed).unwrap();
        drop(closed_open);

        registry.insert(Name::from_static("open"), open).unwrap();

        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn same_text_with_different_message_types_names_two_actors() {
        let registry = Registry::default();
        let (bytes, _bytes_open) = open_actor::<u8>();
        let (words, _words_open) = open_actor::<u16>();

        let results = (
            registry.insert(Name::from_static("a"), bytes),
            registry.insert(Name::from_static("a"), words),
        );

        assert!(matches!(results, (Ok(()), Ok(()))), "{results:?}");
    }

    #[test]
    fn registry_debug_output_hides_the_entries() {
        assert_eq!(format!("{:?}", Registry::default()), "Registry { .. }");
    }
}
