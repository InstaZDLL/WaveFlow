//! Handing a value to an audio callback, and taking it back, with no lock
//! and no allocation or free on the callback's side.
//!
//! The control side boxes the value and leaves it in a slot ([`Handoff::offer`]).
//! The callback picks it up when it is ready to ([`Receiver::adopt`]) and
//! pushes the one it held onto a list, which the control side empties and
//! frees the next time it comes by. Nothing is ever freed where the audio
//! runs.

use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Arc;

struct Node<T> {
    /// `None` takes away what the callback held and gives it nothing.
    value: Option<T>,
    next: *mut Node<T>,
}

/// The control side. See the [module](self).
pub struct Handoff<T> {
    /// Offered, not picked up yet.
    incoming: AtomicPtr<Node<T>>,
    /// Given back by the callback, to be freed here.
    retired: AtomicPtr<Node<T>>,
}

// SAFETY: the nodes are owned by whichever side holds their pointer, and
// change hands through atomic swaps only; the values themselves cross
// threads, hence `T: Send`.
unsafe impl<T: Send> Send for Handoff<T> {}
unsafe impl<T: Send> Sync for Handoff<T> {}
unsafe impl<T: Send> Send for Receiver<T> {}

impl<T> Handoff<T> {
    /// A slot and the one receiver that reads it.
    pub fn new() -> (Arc<Self>, Receiver<T>) {
        let handoff = Arc::new(Self {
            incoming: AtomicPtr::new(ptr::null_mut()),
            retired: AtomicPtr::new(ptr::null_mut()),
        });
        let receiver = Receiver {
            handoff: handoff.clone(),
            held: ptr::null_mut(),
        };
        (handoff, receiver)
    }

    /// Leave `value` for the callback, in place of anything it has not
    /// picked up yet; `None` to take away what it holds. Frees what the
    /// callback gave back since the last call.
    pub fn offer(&self, value: Option<T>) {
        let node = Box::into_raw(Box::new(Node {
            value,
            next: ptr::null_mut(),
        }));
        let unseen = self.incoming.swap(node, Ordering::AcqRel);
        if !unseen.is_null() {
            // SAFETY: it left the slot in the swap, so nobody else has it.
            drop(unsafe { Box::from_raw(unseen) });
        }
        self.collect();
    }

    /// Free what the callback gave back.
    pub fn collect(&self) {
        let mut node = self.retired.swap(ptr::null_mut(), Ordering::AcqRel);
        while !node.is_null() {
            // SAFETY: the whole list left with the swap, and each node was
            // a box when it was offered.
            let owned = unsafe { Box::from_raw(node) };
            node = owned.next;
        }
    }
}

impl<T> Drop for Handoff<T> {
    fn drop(&mut self) {
        let unseen = self.incoming.swap(ptr::null_mut(), Ordering::AcqRel);
        if !unseen.is_null() {
            // SAFETY: as in `offer`.
            drop(unsafe { Box::from_raw(unseen) });
        }
        self.collect();
    }
}

/// The callback's side.
pub struct Receiver<T> {
    handoff: Arc<Handoff<T>>,
    held: *mut Node<T>,
}

impl<T> Receiver<T> {
    /// Whether something waits to be adopted. One atomic load.
    pub fn pending(&self) -> bool {
        !self.handoff.incoming.load(Ordering::Acquire).is_null()
    }

    /// Take what was offered, giving back what was held. `false` when
    /// nothing was.
    pub fn adopt(&mut self) -> bool {
        if !self.pending() {
            return false;
        }
        let node = self
            .handoff
            .incoming
            .swap(ptr::null_mut(), Ordering::AcqRel);
        if node.is_null() {
            return false;
        }
        let old = std::mem::replace(&mut self.held, node);
        self.retire(old);
        true
    }

    /// What is held.
    pub fn get(&mut self) -> Option<&mut T> {
        // SAFETY: `held` is null or a node this receiver alone owns.
        unsafe { self.held.as_mut() }.and_then(|node| node.value.as_mut())
    }

    /// Push `node` onto the list the control side frees. This is the only
    /// place that pushes and the other side only ever takes the whole list,
    /// so the head cannot come back as another node in between.
    fn retire(&self, node: *mut Node<T>) {
        if node.is_null() {
            return;
        }
        let retired = &self.handoff.retired;
        let mut head = retired.load(Ordering::Acquire);
        loop {
            // SAFETY: `node` is owned here until the exchange succeeds.
            unsafe { (*node).next = head };
            match retired.compare_exchange_weak(head, node, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(now) => head = now,
            }
        }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let held = std::mem::replace(&mut self.held, ptr::null_mut());
        self.retire(held);
    }
}
