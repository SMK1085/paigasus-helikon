//! Decides if a cut response body still holds a complete turn (SMA-898).
//!
//! The `[DONE]` frame can be lost when the body is cut. So a transport error
//! after the last chunk does not show if the turn is complete. [`CutState`]
//! follows the data chunks and answers this question for the driver.

/// What one data chunk says about the end of the turn.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ChunkFacts {
    /// The chunk contradicts a complete turn, in every state.
    pub(crate) contradicts: bool,
    /// The chunk has content.
    pub(crate) content: bool,
    /// The chunk has a usable stop reason.
    pub(crate) stop: bool,
    /// The chunk has a token count that is not zero.
    pub(crate) usage: bool,
}

/// What a cut of the body means at this point of the stream.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CutState {
    /// No stop reason yet.
    #[default]
    Open,
    /// A stop reason came, but no usage with it or after it.
    StopSeen,
    /// The turn is complete if the body is cut now.
    Complete,
    /// Data came that contradicts a complete turn. This state is final.
    Spoiled,
}

impl CutState {
    /// The state after one parsed data chunk.
    pub(crate) fn after(self, f: ChunkFacts) -> Self {
        match self {
            Self::Spoiled => Self::Spoiled,
            _ if f.contradicts => Self::Spoiled,
            Self::StopSeen | Self::Complete if f.content => Self::Spoiled,
            _ if f.stop && f.usage => Self::Complete,
            Self::Open if f.stop => Self::StopSeen,
            Self::StopSeen if f.usage => Self::Complete,
            same => same,
        }
    }

    /// The state after a data chunk that the driver skipped, or that has a stop
    /// reason that is not usable.
    pub(crate) fn after_unusable(self) -> Self {
        match self {
            Self::Open => Self::Open,
            _ => Self::Spoiled,
        }
    }
}

/// A fixed label for the kind of a body error. It holds no URL and no error
/// text, so the driver can log it.
pub(crate) fn cut_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if e.is_decode() {
        "decode"
    } else if e.is_body() {
        "body"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [CutState; 4] = [
        CutState::Open,
        CutState::StopSeen,
        CutState::Complete,
        CutState::Spoiled,
    ];

    fn f(contradicts: bool, content: bool, stop: bool, usage: bool) -> ChunkFacts {
        ChunkFacts {
            contradicts,
            content,
            stop,
            usage,
        }
    }

    #[test]
    fn stop_with_usage_completes() {
        let s = CutState::Open.after(f(false, true, true, true));
        assert_eq!(s, CutState::Complete);
    }

    #[test]
    fn usage_after_stop_completes() {
        let s = CutState::Open.after(f(false, false, true, false));
        assert_eq!(s, CutState::StopSeen);
        assert_eq!(s.after(f(false, false, false, true)), CutState::Complete);
    }

    #[test]
    fn usage_before_stop_does_not_count() {
        let s = CutState::Open.after(f(false, false, false, true));
        assert_eq!(s, CutState::Open);
        assert_eq!(s.after(f(false, false, true, false)), CutState::StopSeen);
    }

    #[test]
    fn content_after_stop_is_final() {
        for from in [CutState::StopSeen, CutState::Complete] {
            let s = from.after(f(false, true, false, false));
            assert_eq!(s, CutState::Spoiled, "from {from:?}");
            assert_eq!(s.after(f(false, false, false, true)), CutState::Spoiled);
            assert_eq!(s.after(f(false, false, true, true)), CutState::Spoiled);
        }
    }

    #[test]
    fn repeated_stop_with_content_spoils() {
        let s = CutState::Complete.after(f(false, true, true, true));
        assert_eq!(s, CutState::Spoiled);
    }

    #[test]
    fn repeated_stop_with_usage_completes() {
        let s = CutState::StopSeen.after(f(false, false, true, true));
        assert_eq!(s, CutState::Complete);
    }

    #[test]
    fn contradiction_spoils_every_state() {
        for from in ALL {
            let s = from.after(f(true, false, true, true));
            assert_eq!(s, CutState::Spoiled, "from {from:?}");
        }
    }

    #[test]
    fn skipped_chunk_spoils_after_a_stop() {
        assert_eq!(CutState::Open.after_unusable(), CutState::Open);
        for from in [CutState::StopSeen, CutState::Complete, CutState::Spoiled] {
            assert_eq!(from.after_unusable(), CutState::Spoiled, "from {from:?}");
        }
    }

    #[test]
    fn empty_chunk_changes_nothing() {
        for from in ALL {
            assert_eq!(from.after(ChunkFacts::default()), from);
        }
    }
}
