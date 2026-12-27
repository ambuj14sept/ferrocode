//! The terminal one page is showing. Only a new mount or an explicit action
//! can start a shell. An empty view after a kill must stay empty.
use crate::protocol::TermTarget;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAction {
    Kill,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalView {
    Requested(TermTarget),
    Connecting(u32),
    Live {
        id: u32,
        shell: u64,
    },
    Closing {
        id: u32,
        shell: u64,
        action: CloseAction,
    },
    Exited(u32),
    Empty,
}

impl TerminalView {
    pub fn id(self) -> Option<u32> {
        match self {
            Self::Connecting(id)
            | Self::Live { id, .. }
            | Self::Closing { id, .. }
            | Self::Exited(id) => Some(id),
            _ => None,
        }
    }

    pub fn shell(self) -> Option<u64> {
        match self {
            Self::Live { shell, .. } | Self::Closing { shell, .. } => Some(shell),
            _ => None,
        }
    }

    pub fn pending(self) -> bool {
        matches!(
            self,
            Self::Connecting(_) | Self::Closing { .. } | Self::Requested(_)
        )
    }

    pub fn ended(self, id: u32, natural: bool) -> Self {
        if self.id() != Some(id) {
            return self;
        }
        match self {
            Self::Closing {
                action: CloseAction::Restart,
                ..
            } => Self::Requested(TermTarget::New),
            Self::Live { .. } if natural => Self::Exited(id),
            _ => Self::Empty,
        }
    }

    pub fn cancel_close(self) -> Self {
        match self {
            Self::Closing { id, shell, .. } => Self::Live { id, shell },
            _ => self,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kill_does_not_start_a_replacement_and_busy_cancel_keeps_the_stream() {
        let kill = TerminalView::Closing {
            id: 1,
            shell: 17,
            action: CloseAction::Kill,
        };
        assert_eq!(kill.cancel_close(), TerminalView::Live { id: 1, shell: 17 });
        assert_eq!(kill.ended(1, false), TerminalView::Empty);
        assert_eq!(kill.ended(1, true), TerminalView::Empty);
    }

    #[test]
    fn restart_waits_for_its_own_ack_and_old_exits_do_not_close_a_new_view() {
        let restart = TerminalView::Closing {
            id: 3,
            shell: 19,
            action: CloseAction::Restart,
        };
        assert_eq!(restart.ended(2, false), restart);
        assert_eq!(
            restart.ended(3, false),
            TerminalView::Requested(TermTarget::New)
        );
        let current = TerminalView::Live { id: 4, shell: 20 };
        assert_eq!(current.ended(3, true), current);
        assert_eq!(current.ended(4, true), TerminalView::Exited(4));
        assert_eq!(current.ended(4, false), TerminalView::Empty);
    }
}
