// SPDX-License-Identifier: Apache-2.0
//! Parcours des chemins lus par les gardes.

use crate::ast::Guard;
use crate::values::ProjectionPath;

pub(super) fn for_each_guard_path<'a>(
    guard: &'a Guard,
    pointer: &str,
    visit: &mut impl FnMut(&'a Guard, &'a ProjectionPath, String),
) {
    match guard {
        Guard::Eq { path, .. }
        | Guard::Ne { path, .. }
        | Guard::Lt { path, .. }
        | Guard::Lte { path, .. }
        | Guard::Gt { path, .. }
        | Guard::Gte { path, .. }
        | Guard::In { path, .. }
        | Guard::Exists { path } => visit(guard, path, format!("{pointer}/path")),
        Guard::All { terms } | Guard::Any { terms } => {
            for (index, term) in terms.iter().enumerate() {
                for_each_guard_path(term, &format!("{pointer}/terms/{index}"), visit);
            }
        }
        Guard::Not { term } => for_each_guard_path(term, &format!("{pointer}/term"), visit),
    }
}
