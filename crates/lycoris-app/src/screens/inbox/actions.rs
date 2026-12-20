//! The Inbox actions. `Show` and `MarkAllRead` work from anywhere (registered in
//! [`super::init`]); the rest act on the list's selection and are handled by the screen.

use gpui::actions;

actions!(
    inbox,
    [
        /// Shows the Inbox (Ctrl+6).
        Show,
        /// Opens the thread under the cursor: its pull request, issue or workflow run in
        /// Lycoris, anything else on GitHub; marks it read (Enter).
        Open,
        /// Marks the selected threads done; they leave the inbox until new activity (E).
        Done,
        /// Marks the selected threads read (Shift+I).
        MarkRead,
        /// Saves the selected threads for later, or unsaves them when all are saved (S).
        Save,
        /// Unsubscribes from the selected threads (M).
        Unsubscribe,
        /// Subscribes to the selected threads again.
        Subscribe,
        /// Adds the thread under the cursor to the selection, or takes it out (X).
        ToggleSelect,
        /// Moves the cursor down, selecting the rows it passes (Shift+↓).
        ExtendNext,
        /// Moves the cursor up, selecting the rows it passes (Shift+↑).
        ExtendPrevious,
        /// Opens the thread under the cursor on GitHub.
        OpenOnGitHub,
        /// Marks every notification read up to what the inbox shows.
        MarkAllRead,
        /// Shows the unread notifications (Alt+1).
        ShowUnread,
        /// Shows every notification (Alt+2).
        ShowAll,
        /// Shows the threads the user takes part in (Alt+3).
        ShowParticipating,
        /// Shows the threads saved for later (Alt+4).
        ShowSaved,
        /// Shows the Notifications segment.
        ShowNotifications,
        /// Shows the Pull requests segment: the cross-repository dashboard.
        ShowPullRequests,
    ]
);
