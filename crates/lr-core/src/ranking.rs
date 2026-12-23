/// A candidate at its place in a ranking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranked<C> {
    /// The candidate.
    pub candidate: C,
    /// What the ranking compared, for messages.
    pub reason: String,
}
