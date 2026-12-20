//! The drag's one action: Esc cancels a drag in progress. It is bound in the `Dragging` key
//! context, which a list adds to its own while rows are dragged over it, so it wins over the
//! screen's Esc (back, close) only then.

gpui::actions!(
    drag,
    [
        /// Cancels the drag in progress: nothing is dropped.
        Cancel
    ]
);
