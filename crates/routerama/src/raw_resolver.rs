// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::ToString as _;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use routerama_build::Route;
use routerama_build::trie::{Leaf, Trie, build_trie, capture_field_names};
use smallvec::SmallVec;

use crate::captures::materialize;
use crate::codegen_helpers::{ScannedPath, scan_path, split_verb};
use crate::raw_match::{INLINE_CAPTURES, RawMatch};
use crate::route_table::{RouteHit, RouteTable, RouteTemplate};
use crate::rt_node::RtNode;
use crate::walk::Walk;

/// Segment offsets retained on the stack for each resolution.
///
/// Sixteen covers typical HTTP route depths without allocating. The paired
/// 16/17-segment benchmarks track this boundary: increasing it grows the two
/// `usize` scratch arrays in every resolver call, while decreasing it makes
/// shallower requests spill their offsets to the heap.
const INLINE_SEGMENTS: usize = 16;

const fn uses_heap_offsets(segment_count: usize) -> bool {
    segment_count > INLINE_SEGMENTS
}

/// A resolver for routes registered at run time.
pub struct RawResolver<T = ()> {
    root: RtNode,
    max_segments: usize,
    any_verb: bool,
    /// Values indexed by [`Leaf::route_index`].
    payloads: Box<[T]>,
    /// Route templates and parameter names indexed by [`Leaf::route_index`].
    routes: Box<[RouteRecord]>,
}

/// The route template and the parameter names of one registered route.
struct RouteRecord {
    template: RouteTemplate,
    parameters: Box<[Cow<'static, str>]>,
}

impl RawResolver<()> {
    /// Builds a runtime resolver from a route set, with no per-route value.
    #[must_use]
    pub fn new(routes: impl IntoIterator<Item = Route>) -> Self {
        let routes: Vec<Route> = routes.into_iter().collect();
        let payloads = vec![(); routes.len()].into_boxed_slice();
        Self::build(&routes, payloads)
    }
}

impl<T> RawResolver<T> {
    /// Builds a resolver from `(route, value)` pairs.
    #[must_use]
    pub fn with_values(entries: impl IntoIterator<Item = (Route, T)>) -> Self {
        let (routes, payloads): (Vec<Route>, Vec<T>) = entries.into_iter().unzip();
        Self::build(&routes, payloads.into_boxed_slice())
    }

    /// Compiles an already-built trie of `routes` with its route-aligned payload table.
    pub(crate) fn with_trie(routes: &[Route], payloads: Box<[T]>, trie: Trie) -> Self {
        Self::compile(routes, trie, payloads)
    }

    fn build(routes: &[Route], payloads: Box<[T]>) -> Self {
        let trie = build_trie(routes);
        Self::compile(routes, trie, payloads)
    }

    fn compile(routes: &[Route], trie: Trie, payloads: Box<[T]>) -> Self {
        let routes = routes
            .iter()
            .map(|route| {
                let template = route.template();
                RouteRecord {
                    template: RouteTemplate::Shared(template.to_string().into()),
                    parameters: capture_field_names(template.segments())
                        .iter()
                        .map(|name| Cow::Owned(name.join(".")))
                        .collect(),
                }
            })
            .collect();
        Self {
            root: RtNode::compile(trie.root),
            max_segments: trie.max_segments,
            any_verb: trie.any_verb,
            payloads,
            routes,
        }
    }

    /// Whether request paths are split at a trailing `:verb`.
    #[must_use]
    pub fn splits_verbs(&self) -> bool {
        self.any_verb
    }

    /// Returns the maximum segment depth of registered dynamic routes.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub const fn max_segments(&self) -> usize {
        self.max_segments
    }

    /// Enables verb splitting when another route source requires it.
    pub fn force_verb_split(&mut self, force: bool) {
        self.any_verb = self.any_verb || force;
    }
}

impl<T> fmt::Debug for RawResolver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawResolver")
            .field("routes", &self.payloads.len())
            .field("max_segments", &self.max_segments)
            .field("any_verb", &self.any_verb)
            .finish_non_exhaustive()
    }
}

impl<T> RawResolver<T> {
    /// Resolves `method` + `path`, returning the matched route or [`None`].
    ///
    /// `method` is matched by exact, case-sensitive token (e.g. `"GET"`), so pass
    /// the request method verbatim. [`HttpMethod`](crate::HttpMethod) may be
    /// passed directly, as it implements [`AsRef<str>`].
    ///
    /// Resolution does not use request-dependent recursion. Segment-offset
    /// scratch storage is bounded by the lesser of the request segment count
    /// and configured route depth, while the pending-action stack is bounded by
    /// the number of matching overlapping branches (such as multiple matching
    /// intra-segment affixes at a segment) along the traversal; deep paths,
    /// wide overlapping route sets, or many captures may allocate.
    #[inline]
    pub fn resolve<'p, P>(&'p self, method: impl AsRef<str>, path: &'p P) -> Option<RawMatch<'p, T>>
    where
        P: AsRef<str> + ?Sized,
    {
        self.resolve_checked(method, path).ok().flatten()
    }

    #[inline]
    #[doc(hidden)]
    pub fn resolve_checked<'p, P>(
        &'p self,
        method: impl AsRef<str>,
        path: &'p P,
    ) -> Result<Option<RawMatch<'p, T>>, crate::codegen_helpers::InvalidPath>
    where
        P: AsRef<str> + ?Sized,
    {
        self.resolve_scanned_checked(method, path, |leaf, value, path| {
            let mut values: SmallVec<[&'p str; INLINE_CAPTURES]> = capture_values(leaf.vars.len());
            for plan in &leaf.vars {
                values.push(materialize(plan, path));
            }
            RawMatch { leaf, values, value }
        })
    }

    #[inline]
    #[doc(hidden)]
    /// Resolves a path and invokes `finish` before its scan offsets expire.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidPath`](crate::codegen_helpers::InvalidPath) when `path`
    /// contains a query or fragment delimiter.
    pub fn resolve_scanned_checked<'r, 'p, P, R>(
        &'r self,
        method: impl AsRef<str>,
        path: &'p P,
        finish: impl for<'s> FnOnce(&'r Leaf, &'r T, &ScannedPath<'p, 's>) -> R,
    ) -> Result<Option<R>, crate::codegen_helpers::InvalidPath>
    where
        P: AsRef<str> + ?Sized,
    {
        let method = method.as_ref();
        let path = path.as_ref();
        let (body, verb) = if self.any_verb { split_verb(path) } else { (path, None) };

        // #[gamma::skip(literal.int_increment, reason = "Scanning overwrites every exposed start offset and ScannedPath hides all unwritten slots")]
        let mut inline_starts = [0_usize; INLINE_SEGMENTS];
        // #[gamma::skip(literal.int_increment, reason = "Scanning overwrites every exposed end offset and ScannedPath hides all unwritten slots")]
        let mut inline_ends = [0_usize; INLINE_SEGMENTS];
        // #[gamma::skip(relational.le_to_lt, reason = "At the sixteen-slot boundary the general scan uses the identical inline capacity and bounded offset prefix")]
        if self.max_segments <= INLINE_SEGMENTS {
            let path = scan_path(body, &mut inline_starts[..self.max_segments], &mut inline_ends[..self.max_segments]);
            if !path.is_valid() {
                return Err(crate::codegen_helpers::InvalidPath);
            }
            let walk = Walk { path: &path, method, verb };
            // #[gamma::skip(cond.always_true, reason = "When any_verb is false, every leaf's verb and the unsplit request verb are None; enabling the verb equality check therefore preserves every dispatch result")]
            let leaf = if self.any_verb {
                walk.descend_iterative::<true>(&self.root)
            } else {
                walk.descend_iterative::<false>(&self.root)
            };
            let Some(leaf) = leaf else {
                return Ok(None);
            };
            let value = &self.payloads[leaf.route_index];
            return Ok(Some(finish(leaf, value, &path)));
        }

        let path = scan_path(body, &mut inline_starts, &mut inline_ends);
        if !path.is_valid() {
            return Err(crate::codegen_helpers::InvalidPath);
        }
        // #[gamma::skip(cond.always_true, reason = "The heap fallback rescans into the identical min(segment_count,max_segments) exposed prefix before the same finish callback")]
        if uses_heap_offsets(path.count()) {
            return Ok(self.resolve_with_heap_offsets(method, body, verb, path.count(), finish));
        }

        Ok(self.finish_scanned(method, verb, &path, finish))
    }

    #[inline]
    #[doc(hidden)]
    /// Resolves using an already-validated [`ScannedPath`], falling back to a
    /// heap scan only when the dynamic trie requires more segment offsets than
    /// the caller captured.
    pub fn resolve_with_scanned<'r, 'p, R>(
        &'r self,
        method: &str,
        verb: Option<&str>,
        path: &ScannedPath<'p, '_>,
        finish: impl for<'s> FnOnce(&'r Leaf, &'r T, &ScannedPath<'p, 's>) -> R,
    ) -> Option<R> {
        // #[gamma::skip(iter.min_to_max, reason = "The heap fallback rescans into the identical min(count,max_segments) exposed prefix before the same finish callback; this bound only avoids a heap rescan")]
        let needed = path.count().min(self.max_segments);
        // #[gamma::skip(cond.always_false, relational.ge_to_gt, reason = "The heap fallback rescans into the identical min(count,max_segments) exposed prefix before the same finish callback; this guard only avoids a heap rescan")]
        if path.capacity() >= needed {
            return self.finish_scanned(method, verb, path, finish);
        }
        self.resolve_with_heap_offsets(method, path.body(), verb, path.count(), finish)
    }

    #[inline]
    #[must_use]
    #[doc(hidden)]
    /// Matches a route table entry using an already-validated [`ScannedPath`].
    pub fn match_route_with_scanned<'p>(&self, method: &str, verb: Option<&str>, path: &ScannedPath<'p, '_>) -> Option<RouteHit<'_, 'p>> {
        self.resolve_with_scanned(method, verb, path, |leaf, _, path| {
            let record = &self.routes[leaf.route_index];
            let mut captures = capture_values(leaf.vars.len());
            for plan in &leaf.vars {
                captures.push(materialize(plan, path));
            }
            RouteHit {
                template: &record.template,
                names: &record.parameters,
                captures,
            }
        })
    }

    fn resolve_with_heap_offsets<'r, 'p, R>(
        &'r self,
        method: &str,
        body: &'p str,
        verb: Option<&str>,
        segment_count: usize,
        finish: impl for<'s> FnOnce(&'r Leaf, &'r T, &ScannedPath<'p, 's>) -> R,
    ) -> Option<R> {
        let capacity = segment_count.min(self.max_segments);
        let mut heap_offsets = vec![0_usize; capacity * 2];
        let (starts, ends) = heap_offsets.split_at_mut(capacity);
        let path = scan_path(body, starts, ends);
        self.finish_scanned(method, verb, &path, finish)
    }

    fn finish_scanned<'r, 'p, R>(
        &'r self,
        method: &str,
        verb: Option<&str>,
        path: &ScannedPath<'p, '_>,
        finish: impl for<'s> FnOnce(&'r Leaf, &'r T, &ScannedPath<'p, 's>) -> R,
    ) -> Option<R> {
        let walk = Walk { path, method, verb };
        // #[gamma::skip(cond.always_true, reason = "When any_verb is false, every leaf's verb and the unsplit request verb passed by both callers are None; enabling the verb equality check preserves every dispatch result")]
        let leaf = if self.any_verb {
            walk.descend_iterative::<true>(&self.root)
        } else {
            walk.descend_iterative::<false>(&self.root)
        }?;
        let value = &self.payloads[leaf.route_index];
        Some(finish(leaf, value, path))
    }
}

impl<T> RouteTable for RawResolver<T> {
    fn match_route<'p>(&self, method: &str, path: &'p str) -> Option<RouteHit<'_, 'p>> {
        self.resolve_scanned_checked(method, path, |leaf, _, path| {
            let record = &self.routes[leaf.route_index];
            let mut captures = capture_values(leaf.vars.len());
            for plan in &leaf.vars {
                captures.push(materialize(plan, path));
            }
            RouteHit {
                template: &record.template,
                names: &record.parameters,
                captures,
            }
        })
        .ok()
        .flatten()
    }
}

#[inline]
fn capture_values<'p>(count: usize) -> SmallVec<[&'p str; INLINE_CAPTURES]> {
    // #[gamma::skip(cond.always_false, relational.le_to_lt, reason = "At or below inline capacity SmallVec::with_capacity retains inline storage and the identical empty value")]
    if count <= INLINE_CAPTURES {
        SmallVec::new()
    } else {
        SmallVec::with_capacity(count)
    }
}

#[cfg(test)]
mod tests {
    use alloc::borrow::ToOwned;
    use alloc::format;
    use alloc::string::String;
    use core::fmt::Write as _;

    use http_path_template::{Grammar, PathTemplate};
    use routerama_build::trie::VarPlan;

    use super::*;
    use crate::route_match::RouteMatch;

    #[test]
    fn materialize_rest_captures_the_remainder_or_nothing() {
        let plan = VarPlan::Rest {
            field: "path".to_owned(),
            key: "path".to_owned(),
            a: 1,
        };
        let (mut starts, mut ends) = ([0; 3], [0; 3]);
        let populated = scan_path("/files/a/b", &mut starts, &mut ends);
        assert_eq!(materialize(&plan, &populated), "a/b");

        let (mut starts, mut ends) = ([0; 1], [0; 1]);
        let empty = scan_path("/files", &mut starts, &mut ends);
        assert_eq!(materialize(&plan, &empty), "");
    }

    #[test]
    fn materialize_affix_strips_the_prefix_and_suffix() {
        let plan = VarPlan::Affix {
            field: "id".to_owned(),
            key: "id".to_owned(),
            a: 0,
            prefix_len: 4,
            suffix_len: 4,
        };
        let (mut starts, mut ends) = ([0; 1], [0; 1]);
        let path = scan_path("/img-cat.png", &mut starts, &mut ends);
        assert_eq!(materialize(&plan, &path), "cat");
    }

    #[test]
    fn debug_reports_the_router_shape() {
        let router = RawResolver::new([Route::new(
            "Get",
            "GET",
            PathTemplate::parse("/a/{x}", Grammar::default()).expect("valid template"),
        )]);
        let debug = format!("{router:?}");
        assert!(debug.contains("RawResolver"), "{debug}");
        assert!(debug.contains("max_segments"), "{debug}");
        assert!(debug.contains("any_verb"), "{debug}");
    }

    #[test]
    fn capture_storage_reserves_for_large_capture_sets() {
        let count = INLINE_CAPTURES + 1;
        assert!(capture_values(count).capacity() >= count);
    }

    #[test]
    fn deep_route_set_spills_the_offset_buffers_to_the_heap() {
        assert!(!uses_heap_offsets(INLINE_SEGMENTS));
        assert!(uses_heap_offsets(INLINE_SEGMENTS + 1));

        let depth = INLINE_SEGMENTS + 4;
        let mut template = String::new();
        for i in 0..depth {
            let _ = write!(template, "/{{v{i}}}");
        }
        template.push_str(":watch");

        let router = RawResolver::new([Route::new(
            "Deep",
            "GET",
            PathTemplate::parse(&template, Grammar::default()).expect("valid template"),
        )]);

        let mut path = String::new();
        for i in 0..depth {
            let _ = write!(path, "/seg{i}");
        }
        path.push_str(":watch");
        let matched = router.resolve("GET", &path).expect("deep route matches through the heap buffers");
        assert_eq!(matched.name(), "Deep");
        assert_eq!(matched.capture("v0"), Some("seg0"));
        assert_eq!(
            matched.capture(&format!("v{}", depth - 1)),
            Some(format!("seg{}", depth - 1).as_str())
        );
        assert!(router.resolve("GET", "/shallow").is_none());
        assert!(matches!(
            router.resolve_checked("GET", "/shallow?query"),
            Err(crate::codegen_helpers::InvalidPath)
        ));
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn deeply_nested_route_builds_resolves_and_drops_without_overflowing() {
        let mut template = String::new();
        for index in 0..10_000 {
            let _ = write!(template, "/s{index}");
        }
        let router = RawResolver::new([Route::new(
            "Deep",
            "GET",
            PathTemplate::parse(&template, Grammar::default()).expect("valid deep template"),
        )]);
        assert!(router.resolve("GET", &template).is_some());
        drop(router);
    }

    #[test]
    fn with_values_hands_back_the_registered_value() {
        let mk = |name: &str, pattern: &str| {
            Route::new(
                name,
                "GET",
                PathTemplate::parse(pattern, Grammar::default()).expect("valid template"),
            )
        };
        let resolver = RawResolver::with_values([(mk("ListBooks", "/books"), 10_u32), (mk("GetBook", "/books/{book}"), 20_u32)]);

        let hit = resolver.resolve("GET", "/books/rust").expect("match");
        assert_eq!(*hit.value(), 20);
        assert_eq!(hit.name(), "GetBook");
        assert_eq!(hit.capture("book"), Some("rust"));

        assert_eq!(*resolver.resolve("GET", "/books").expect("match").value(), 10);
        assert!(resolver.resolve("POST", "/books").is_none());
    }

    #[test]
    fn stored_handlers_dispatch_without_a_by_name_lookup() {
        let mk = |name: &str, pattern: &str| {
            Route::new(
                name,
                "GET",
                PathTemplate::parse(pattern, Grammar::default()).expect("valid template"),
            )
        };
        let resolver = RawResolver::with_values([
            (
                mk("ListBooks", "/books"),
                (|_m| "list".to_owned()) as fn(&dyn RouteMatch<'_>) -> String,
            ),
            (
                mk("GetBook", "/books/{book}"),
                (|m| format!("get {}", m.capture("book").unwrap_or("?"))) as fn(&dyn RouteMatch<'_>) -> String,
            ),
        ]);

        let matched = resolver.resolve("GET", "/books/rust").expect("match");
        let handler = *matched.value();
        assert_eq!(handler(&matched), "get rust");

        let listed = resolver.resolve("GET", "/books").expect("match");
        assert_eq!((*listed.value())(&listed), "list");
    }
}
