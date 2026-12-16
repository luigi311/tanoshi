/// Which part of a list to get. `C` is the position of an entry in it.
#[derive(Debug, Clone, Copy)]
pub struct Page<C> {
    pub after: Option<C>,
    pub before: Option<C>,
    /// How many entries from the start. Not used together with `last`.
    pub first: Option<usize>,
    /// How many entries from the end.
    pub last: Option<usize>,
}

impl<C> Page<C> {
    pub fn new(
        after: Option<C>,
        before: Option<C>,
        first: Option<usize>,
        last: Option<usize>,
    ) -> Result<Self, &'static str> {
        if first.is_some() && last.is_some() {
            return Err("\"first\" and \"last\" can't be used together");
        }
        Ok(Self {
            after,
            before,
            first,
            last,
        })
    }

    pub fn next_entry(after: C) -> Self {
        Self {
            after: Some(after),
            before: None,
            first: Some(1),
            last: None,
        }
    }

    pub fn previous_entry(before: C) -> Self {
        Self {
            after: None,
            before: Some(before),
            first: None,
            last: Some(1),
        }
    }
}
