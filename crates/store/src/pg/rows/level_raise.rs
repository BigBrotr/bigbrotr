//! The columns `tbl` and `state` of `level_raise`: a derived table to rebuild after a level raise of a kind. The jobs
//! write the rows and decide the rebuild; docs/spec/statistics.md#level-raise says which raise marks which table.

use super::text_enum;

text_enum! {
    Table {
        Deletion = "deletion",
        FacetMonth = "facet_month",
    }
}

text_enum! {
    State {
        Waiting = "waiting",
        Rebuilding = "rebuilding",
        Done = "done",
    }
}
