//! The bundled icon set.

/// An icon from the bundled set. Add a variant together with its SVG in `assets/icons/ui/`
/// (Lucide 1.87.0, `stroke-width` set to 1.5 unless [`IconName::stroke_width`] says
/// otherwise); the tests check that both exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconName {
    /// Behind the upstream; pull.
    ArrowDown,
    /// Ahead of the upstream; push.
    ArrowUp,
    /// A toggled menu item or a confirmed state.
    Check,
    /// The heavy check drawn inside a checked checkbox (stroke 3, not 1.5).
    CheckGlyph,
    /// Opens a menu below a title-bar button.
    ChevronDown,
    /// Back to the list a detail was opened from.
    ChevronLeft,
    /// A submenu, or a collapsed tree node.
    ChevronRight,
    /// A select's trigger.
    ChevronsUpDown,
    /// Success in toasts and banners.
    CircleCheck,
    /// An open issue.
    CircleDot,
    /// An issue closed as not planned.
    CircleSlash,
    /// An error in toasts and banners.
    CircleX,
    /// Restore-down window control (two overlapping squares).
    Copy,
    /// A "more" menu.
    Ellipsis,
    /// A file.
    File,
    /// A folder or repository on disk.
    Folder,
    /// A branch.
    GitBranch,
    /// A commit.
    GitCommit,
    /// A merged pull request.
    GitMerge,
    /// An open pull request.
    GitPullRequest,
    /// A closed pull request.
    GitPullRequestClosed,
    /// A draft pull request.
    GitPullRequestDraft,
    /// Notifications, and empty lists.
    Inbox,
    /// Information banners.
    Info,
    /// The spinner (rotated while work runs).
    LoaderCircle,
    /// Minimize window control.
    Minus,
    /// "Add" actions.
    Plus,
    /// Fetch.
    RefreshCw,
    /// The command palette trigger and search fields.
    Search,
    /// Settings.
    Settings,
    /// Maximize window control.
    Square,
    /// A tag ref.
    Tag,
    /// Warning banners.
    TriangleAlert,
    /// Close and dismiss.
    X,
    /// No upstream yet: publish the branch.
    CloudUpload,
    /// Offline, in the status bar.
    WifiOff,
    /// Stashes: the sidebar row and the stash list.
    Archive,
    /// History: the sidebar row (Lucide `rotate-ccw-clock`, formerly `history`).
    History,
    /// The history graph toggle.
    GitGraph,
    /// Clone: the first-run and switcher rows.
    Download,
    /// Add a local folder.
    FolderOpen,
    /// Create a new repository.
    FolderPlus,
    /// Sign in with the browser.
    LogIn,
    /// A private repository.
    Lock,
    /// Filter a list.
    Funnel,
    /// Show a list as folders.
    ListTree,
    /// Open in another application.
    ExternalLink,
    /// Add co-authors to a commit.
    UserPlus,
    /// The Changes screen: the working tree's diff against the last commit.
    FileDiff,
    /// The "Tip" alert in Markdown.
    Lightbulb,
    /// The "Important" alert in Markdown (Lucide `message-square-exclamation-point`).
    MessageSquareWarning,
    /// The "Caution" alert in Markdown (Lucide `octagon-exclamation-point`).
    OctagonAlert,
    /// Shows or hides the sidebar (the status bar's left end).
    PanelLeft,
    /// Waiting: a review still required, checks not started (Lucide `circle-dashed`).
    CircleDashed,
    /// A comment count (Lucide `message-square`).
    MessageSquare,
    /// The log viewer's timestamps toggle.
    Clock,
    /// Copies a link to a log line.
    Link,
    /// The Actions screen (Lucide `circle-play`).
    CirclePlay,
    /// A workflow run's artifacts.
    Package,
    /// Saves a notification for later (Lucide `bookmark`).
    Bookmark,
    /// Unsubscribes from a notification thread (Lucide `bell-off`).
    BellOff,
    /// Marks a notification read (Lucide `mail-open`).
    MailOpen,
    /// Edits a value in place (a sidebar section, a comment).
    Pencil,
    /// Adds a reaction to a comment.
    ReactionAdd,
    /// A review request: someone is asked to look.
    Eye,
    /// A milestone.
    Milestone,
    /// A force push, with its compare link.
    GitCompareArrows,
    /// An image in a comment that could not be shown (Lucide `image-off`).
    ImageOff,
}

impl IconName {
    /// Every icon, for tests and pickers.
    pub const ALL: &[Self] = &[
        Self::ArrowDown,
        Self::ArrowUp,
        Self::Check,
        Self::CheckGlyph,
        Self::ChevronDown,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::ChevronsUpDown,
        Self::CircleCheck,
        Self::CircleDot,
        Self::CircleSlash,
        Self::CircleX,
        Self::Copy,
        Self::Ellipsis,
        Self::File,
        Self::Folder,
        Self::GitBranch,
        Self::GitCommit,
        Self::GitMerge,
        Self::GitPullRequest,
        Self::GitPullRequestClosed,
        Self::GitPullRequestDraft,
        Self::Inbox,
        Self::Info,
        Self::LoaderCircle,
        Self::Minus,
        Self::Plus,
        Self::RefreshCw,
        Self::Search,
        Self::Settings,
        Self::Square,
        Self::Tag,
        Self::TriangleAlert,
        Self::X,
        Self::CloudUpload,
        Self::WifiOff,
        Self::Archive,
        Self::History,
        Self::GitGraph,
        Self::Download,
        Self::FolderOpen,
        Self::FolderPlus,
        Self::LogIn,
        Self::Lock,
        Self::Funnel,
        Self::ListTree,
        Self::ExternalLink,
        Self::UserPlus,
        Self::FileDiff,
        Self::Lightbulb,
        Self::MessageSquareWarning,
        Self::OctagonAlert,
        Self::PanelLeft,
        Self::CircleDashed,
        Self::MessageSquare,
        Self::Clock,
        Self::Link,
        Self::CirclePlay,
        Self::Package,
        Self::Bookmark,
        Self::BellOff,
        Self::MailOpen,
        Self::Pencil,
        Self::ReactionAdd,
        Self::Eye,
        Self::Milestone,
        Self::GitCompareArrows,
        Self::ImageOff,
    ];

    /// The asset path GPUI's `svg()` element loads.
    pub fn path(self) -> &'static str {
        match self {
            Self::ArrowDown => "icons/ui/arrow-down.svg",
            Self::ArrowUp => "icons/ui/arrow-up.svg",
            Self::Check => "icons/ui/check.svg",
            Self::CheckGlyph => "icons/ui/check-glyph.svg",
            Self::ChevronDown => "icons/ui/chevron-down.svg",
            Self::ChevronLeft => "icons/ui/chevron-left.svg",
            Self::ChevronRight => "icons/ui/chevron-right.svg",
            Self::ChevronsUpDown => "icons/ui/chevrons-up-down.svg",
            Self::CircleCheck => "icons/ui/circle-check.svg",
            Self::CircleDot => "icons/ui/circle-dot.svg",
            Self::CircleSlash => "icons/ui/circle-slash.svg",
            Self::CircleX => "icons/ui/circle-x.svg",
            Self::Copy => "icons/ui/copy.svg",
            Self::Ellipsis => "icons/ui/ellipsis.svg",
            Self::File => "icons/ui/file.svg",
            Self::Folder => "icons/ui/folder.svg",
            Self::GitBranch => "icons/ui/git-branch.svg",
            Self::GitCommit => "icons/ui/git-commit-horizontal.svg",
            Self::GitMerge => "icons/ui/git-merge.svg",
            Self::GitPullRequest => "icons/ui/git-pull-request.svg",
            Self::GitPullRequestClosed => "icons/ui/git-pull-request-closed.svg",
            Self::GitPullRequestDraft => "icons/ui/git-pull-request-draft.svg",
            Self::Inbox => "icons/ui/inbox.svg",
            Self::Info => "icons/ui/info.svg",
            Self::LoaderCircle => "icons/ui/loader-circle.svg",
            Self::Minus => "icons/ui/minus.svg",
            Self::Plus => "icons/ui/plus.svg",
            Self::RefreshCw => "icons/ui/refresh-cw.svg",
            Self::Search => "icons/ui/search.svg",
            Self::Settings => "icons/ui/settings.svg",
            Self::Square => "icons/ui/square.svg",
            Self::Tag => "icons/ui/tag.svg",
            Self::TriangleAlert => "icons/ui/triangle-exclamation-point.svg",
            Self::X => "icons/ui/x.svg",
            Self::CloudUpload => "icons/ui/cloud-upload.svg",
            Self::WifiOff => "icons/ui/wifi-off.svg",
            Self::Archive => "icons/ui/archive.svg",
            Self::History => "icons/ui/rotate-ccw-clock.svg",
            Self::GitGraph => "icons/ui/git-graph.svg",
            Self::Download => "icons/ui/download.svg",
            Self::FolderOpen => "icons/ui/folder-open.svg",
            Self::FolderPlus => "icons/ui/folder-plus.svg",
            Self::LogIn => "icons/ui/log-in.svg",
            Self::Lock => "icons/ui/lock.svg",
            Self::Funnel => "icons/ui/funnel.svg",
            Self::ListTree => "icons/ui/list-tree.svg",
            Self::ExternalLink => "icons/ui/external-link.svg",
            Self::UserPlus => "icons/ui/user-plus.svg",
            Self::FileDiff => "icons/ui/file-diff.svg",
            Self::Lightbulb => "icons/ui/lightbulb.svg",
            Self::MessageSquareWarning => "icons/ui/message-square-exclamation-point.svg",
            Self::OctagonAlert => "icons/ui/octagon-exclamation-point.svg",
            Self::PanelLeft => "icons/ui/panel-left.svg",
            Self::CircleDashed => "icons/ui/circle-dashed.svg",
            Self::MessageSquare => "icons/ui/message-square.svg",
            Self::Clock => "icons/ui/clock.svg",
            Self::Link => "icons/ui/link.svg",
            Self::CirclePlay => "icons/ui/circle-play.svg",
            Self::Package => "icons/ui/package.svg",
            Self::Bookmark => "icons/ui/bookmark.svg",
            Self::BellOff => "icons/ui/bell-off.svg",
            Self::MailOpen => "icons/ui/mail-open.svg",
            Self::Pencil => "icons/ui/pencil.svg",
            Self::ReactionAdd => "icons/ui/face-slightly-smiling-plus.svg",
            Self::Eye => "icons/ui/eye.svg",
            Self::Milestone => "icons/ui/milestone.svg",
            Self::GitCompareArrows => "icons/ui/git-compare-arrows.svg",
            Self::ImageOff => "icons/ui/image-off.svg",
        }
    }

    /// The stroke width the SVG is drawn with, in 24-unit grid units.
    pub fn stroke_width(self) -> &'static str {
        match self {
            Self::CheckGlyph => "3",
            _ => "1.5",
        }
    }
}

pub(crate) const FILES: &[(&str, &[u8])] = &[
    (
        "icons/ui/arrow-down.svg",
        include_bytes!("../../../assets/icons/ui/arrow-down.svg"),
    ),
    (
        "icons/ui/arrow-up.svg",
        include_bytes!("../../../assets/icons/ui/arrow-up.svg"),
    ),
    (
        "icons/ui/check.svg",
        include_bytes!("../../../assets/icons/ui/check.svg"),
    ),
    (
        "icons/ui/check-glyph.svg",
        include_bytes!("../../../assets/icons/ui/check-glyph.svg"),
    ),
    (
        "icons/ui/chevron-down.svg",
        include_bytes!("../../../assets/icons/ui/chevron-down.svg"),
    ),
    (
        "icons/ui/chevron-left.svg",
        include_bytes!("../../../assets/icons/ui/chevron-left.svg"),
    ),
    (
        "icons/ui/chevron-right.svg",
        include_bytes!("../../../assets/icons/ui/chevron-right.svg"),
    ),
    (
        "icons/ui/chevrons-up-down.svg",
        include_bytes!("../../../assets/icons/ui/chevrons-up-down.svg"),
    ),
    (
        "icons/ui/circle-check.svg",
        include_bytes!("../../../assets/icons/ui/circle-check.svg"),
    ),
    (
        "icons/ui/circle-dot.svg",
        include_bytes!("../../../assets/icons/ui/circle-dot.svg"),
    ),
    (
        "icons/ui/circle-slash.svg",
        include_bytes!("../../../assets/icons/ui/circle-slash.svg"),
    ),
    (
        "icons/ui/circle-x.svg",
        include_bytes!("../../../assets/icons/ui/circle-x.svg"),
    ),
    (
        "icons/ui/copy.svg",
        include_bytes!("../../../assets/icons/ui/copy.svg"),
    ),
    (
        "icons/ui/ellipsis.svg",
        include_bytes!("../../../assets/icons/ui/ellipsis.svg"),
    ),
    (
        "icons/ui/file.svg",
        include_bytes!("../../../assets/icons/ui/file.svg"),
    ),
    (
        "icons/ui/folder.svg",
        include_bytes!("../../../assets/icons/ui/folder.svg"),
    ),
    (
        "icons/ui/git-branch.svg",
        include_bytes!("../../../assets/icons/ui/git-branch.svg"),
    ),
    (
        "icons/ui/git-commit-horizontal.svg",
        include_bytes!("../../../assets/icons/ui/git-commit-horizontal.svg"),
    ),
    (
        "icons/ui/git-merge.svg",
        include_bytes!("../../../assets/icons/ui/git-merge.svg"),
    ),
    (
        "icons/ui/git-pull-request.svg",
        include_bytes!("../../../assets/icons/ui/git-pull-request.svg"),
    ),
    (
        "icons/ui/git-pull-request-closed.svg",
        include_bytes!("../../../assets/icons/ui/git-pull-request-closed.svg"),
    ),
    (
        "icons/ui/git-pull-request-draft.svg",
        include_bytes!("../../../assets/icons/ui/git-pull-request-draft.svg"),
    ),
    (
        "icons/ui/inbox.svg",
        include_bytes!("../../../assets/icons/ui/inbox.svg"),
    ),
    (
        "icons/ui/info.svg",
        include_bytes!("../../../assets/icons/ui/info.svg"),
    ),
    (
        "icons/ui/loader-circle.svg",
        include_bytes!("../../../assets/icons/ui/loader-circle.svg"),
    ),
    (
        "icons/ui/minus.svg",
        include_bytes!("../../../assets/icons/ui/minus.svg"),
    ),
    (
        "icons/ui/plus.svg",
        include_bytes!("../../../assets/icons/ui/plus.svg"),
    ),
    (
        "icons/ui/refresh-cw.svg",
        include_bytes!("../../../assets/icons/ui/refresh-cw.svg"),
    ),
    (
        "icons/ui/search.svg",
        include_bytes!("../../../assets/icons/ui/search.svg"),
    ),
    (
        "icons/ui/settings.svg",
        include_bytes!("../../../assets/icons/ui/settings.svg"),
    ),
    (
        "icons/ui/square.svg",
        include_bytes!("../../../assets/icons/ui/square.svg"),
    ),
    (
        "icons/ui/tag.svg",
        include_bytes!("../../../assets/icons/ui/tag.svg"),
    ),
    (
        "icons/ui/triangle-exclamation-point.svg",
        include_bytes!("../../../assets/icons/ui/triangle-exclamation-point.svg"),
    ),
    (
        "icons/ui/x.svg",
        include_bytes!("../../../assets/icons/ui/x.svg"),
    ),
    (
        "icons/ui/cloud-upload.svg",
        include_bytes!("../../../assets/icons/ui/cloud-upload.svg"),
    ),
    (
        "icons/ui/wifi-off.svg",
        include_bytes!("../../../assets/icons/ui/wifi-off.svg"),
    ),
    (
        "icons/ui/archive.svg",
        include_bytes!("../../../assets/icons/ui/archive.svg"),
    ),
    (
        "icons/ui/rotate-ccw-clock.svg",
        include_bytes!("../../../assets/icons/ui/rotate-ccw-clock.svg"),
    ),
    (
        "icons/ui/git-graph.svg",
        include_bytes!("../../../assets/icons/ui/git-graph.svg"),
    ),
    (
        "icons/ui/download.svg",
        include_bytes!("../../../assets/icons/ui/download.svg"),
    ),
    (
        "icons/ui/folder-open.svg",
        include_bytes!("../../../assets/icons/ui/folder-open.svg"),
    ),
    (
        "icons/ui/folder-plus.svg",
        include_bytes!("../../../assets/icons/ui/folder-plus.svg"),
    ),
    (
        "icons/ui/log-in.svg",
        include_bytes!("../../../assets/icons/ui/log-in.svg"),
    ),
    (
        "icons/ui/lock.svg",
        include_bytes!("../../../assets/icons/ui/lock.svg"),
    ),
    (
        "icons/ui/funnel.svg",
        include_bytes!("../../../assets/icons/ui/funnel.svg"),
    ),
    (
        "icons/ui/list-tree.svg",
        include_bytes!("../../../assets/icons/ui/list-tree.svg"),
    ),
    (
        "icons/ui/external-link.svg",
        include_bytes!("../../../assets/icons/ui/external-link.svg"),
    ),
    (
        "icons/ui/user-plus.svg",
        include_bytes!("../../../assets/icons/ui/user-plus.svg"),
    ),
    (
        "icons/ui/file-diff.svg",
        include_bytes!("../../../assets/icons/ui/file-diff.svg"),
    ),
    (
        "icons/ui/lightbulb.svg",
        include_bytes!("../../../assets/icons/ui/lightbulb.svg"),
    ),
    (
        "icons/ui/message-square-exclamation-point.svg",
        include_bytes!("../../../assets/icons/ui/message-square-exclamation-point.svg"),
    ),
    (
        "icons/ui/octagon-exclamation-point.svg",
        include_bytes!("../../../assets/icons/ui/octagon-exclamation-point.svg"),
    ),
    (
        "icons/ui/panel-left.svg",
        include_bytes!("../../../assets/icons/ui/panel-left.svg"),
    ),
    (
        "icons/ui/circle-dashed.svg",
        include_bytes!("../../../assets/icons/ui/circle-dashed.svg"),
    ),
    (
        "icons/ui/message-square.svg",
        include_bytes!("../../../assets/icons/ui/message-square.svg"),
    ),
    (
        "icons/ui/clock.svg",
        include_bytes!("../../../assets/icons/ui/clock.svg"),
    ),
    (
        "icons/ui/link.svg",
        include_bytes!("../../../assets/icons/ui/link.svg"),
    ),
    (
        "icons/ui/circle-play.svg",
        include_bytes!("../../../assets/icons/ui/circle-play.svg"),
    ),
    (
        "icons/ui/package.svg",
        include_bytes!("../../../assets/icons/ui/package.svg"),
    ),
    (
        "icons/ui/bookmark.svg",
        include_bytes!("../../../assets/icons/ui/bookmark.svg"),
    ),
    (
        "icons/ui/bell-off.svg",
        include_bytes!("../../../assets/icons/ui/bell-off.svg"),
    ),
    (
        "icons/ui/mail-open.svg",
        include_bytes!("../../../assets/icons/ui/mail-open.svg"),
    ),
    (
        "icons/ui/pencil.svg",
        include_bytes!("../../../assets/icons/ui/pencil.svg"),
    ),
    (
        "icons/ui/face-slightly-smiling-plus.svg",
        include_bytes!("../../../assets/icons/ui/face-slightly-smiling-plus.svg"),
    ),
    (
        "icons/ui/eye.svg",
        include_bytes!("../../../assets/icons/ui/eye.svg"),
    ),
    (
        "icons/ui/milestone.svg",
        include_bytes!("../../../assets/icons/ui/milestone.svg"),
    ),
    (
        "icons/ui/git-compare-arrows.svg",
        include_bytes!("../../../assets/icons/ui/git-compare-arrows.svg"),
    ),
    (
        "icons/ui/image-off.svg",
        include_bytes!("../../../assets/icons/ui/image-off.svg"),
    ),
];
