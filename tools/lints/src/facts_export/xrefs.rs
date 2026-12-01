// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! `xref` records: name resolution facts that MIR does not keep. Every
//! resolved HIR path (types in signatures and fields, trait bounds, `use`
//! items, patterns, expressions, `asm!` `sym` operands) and every macro
//! expansion is recorded when its target is defined in another crate outside
//! the standard library. Together with the MIR records they answer "does
//! any other crate name this item", also for types, traits and macros.

use std::collections::HashSet;

use rustc_hir::{
    self as hir, HirId,
    def::{DefKind, Res},
    def_id::{DefId, LocalDefId},
    intravisit::{self, Visitor},
};
use rustc_middle::{hir::nested_filter, ty::TyCtxt};
use rustc_span::{ExpnKind, Span};

use super::{Exporter, json::Record, uses::STD_CRATES};

/// Macro expansions followed outwards from one span; real nesting stays far
/// below this, it only bounds a malformed expansion chain.
const MAX_EXPANSION_DEPTH: usize = 64;

/// How a target is named.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum XrefContext {
    /// A path in a `use` item.
    Use,
    /// Any other path: a type, trait bound, pattern or expression.
    Path,
    /// A macro invoked (bang, attribute or derive) at the place.
    Macro,
}

impl XrefContext {
    fn label(self) -> &'static str {
        match self {
            Self::Use => "use",
            Self::Path => "path",
            Self::Macro => "macro",
        }
    }
}

struct PathVisitor<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    exporter: &'a mut Exporter<'tcx>,
    /// One record per target, file, line and context. Items that one macro
    /// invocation generates share a line, so the first owner stands for
    /// them all.
    seen: HashSet<(DefId, String, u64, XrefContext)>,
    is_in_use: bool,
}

impl<'tcx> PathVisitor<'_, 'tcx> {
    fn record(&mut self, target: DefId, owner: LocalDefId, span: Span, ctx: XrefContext) {
        if target.is_local() || STD_CRATES.contains(&self.tcx.crate_name(target.krate).as_str()) {
            return;
        }
        // A tuple struct or variant named as a constructor is keyed by the
        // struct or variant, as the item records are.
        let target = match self.tcx.def_kind(target) {
            DefKind::Ctor(..) => self.tcx.parent(target),
            _ => target,
        };
        let place = self.exporter.place(span);
        if !self
            .seen
            .insert((target, place.file.clone(), place.line, ctx))
        {
            return;
        }
        let target_key = self.exporter.key(target);
        let owner_key = self.exporter.key(owner.to_def_id());
        Record::new(&mut self.exporter.buf, "xref")
            .str("target", &target_key)
            .str("ctx", ctx.label())
            .str("owner", &owner_key)
            .str("file", &place.file)
            .num("line", place.line)
            .opt("macro", place.mac.as_deref())
            .end();
        self.exporter.bump("xrefs");
    }

    fn res(&mut self, res: Res, span: Span, owner: LocalDefId) {
        if let Res::Def(_, def_id) = res {
            let ctx = if self.is_in_use {
                XrefContext::Use
            } else {
                XrefContext::Path
            };
            self.record(def_id, owner, span, ctx);
        }
        self.macros(span, owner);
    }

    /// Records the macros whose expansion produced `span`, innermost first.
    fn macros(&mut self, span: Span, owner: LocalDefId) {
        if !span.from_expansion() {
            return;
        }
        let mut ctxt = span.ctxt();
        for _ in 0..MAX_EXPANSION_DEPTH {
            if ctxt.is_root() {
                break;
            }
            let data = ctxt.outer_expn_data();
            if let ExpnKind::Macro(..) = data.kind
                && let Some(mac) = data.macro_def_id
            {
                self.record(mac, owner, data.call_site, XrefContext::Macro);
            }
            ctxt = data.call_site.ctxt();
        }
    }
}

impl<'tcx> Visitor<'tcx> for PathVisitor<'_, 'tcx> {
    type NestedFilter = nested_filter::All;

    fn maybe_tcx(&mut self) -> Self::MaybeTyCtxt {
        self.tcx
    }

    fn visit_path(&mut self, path: &hir::Path<'tcx>, id: HirId) {
        let owner = id.owner.def_id;
        self.res(path.res, path.span, owner);
        // Leading segments name modules and types the full path goes
        // through (`kspin::SpinLock` in `kspin::SpinLock::new`).
        for segment in path.segments {
            if segment.res != path.res {
                self.res(segment.res, segment.ident.span, owner);
            }
        }
        intravisit::walk_path(self, path);
    }

    fn visit_use(&mut self, path: &'tcx hir::UsePath<'tcx>, id: HirId) {
        // `walk_use` visits one path per namespace the import resolves in.
        let was_in_use = self.is_in_use;
        self.is_in_use = true;
        intravisit::walk_use(self, path, id);
        self.is_in_use = was_in_use;
    }

    fn visit_expr(&mut self, expr: &'tcx hir::Expr<'tcx>) {
        self.macros(expr.span, expr.hir_id.owner.def_id);
        intravisit::walk_expr(self, expr);
    }

    fn visit_item(&mut self, item: &'tcx hir::Item<'tcx>) {
        // Attribute macros and derives show up only in the spans of the
        // items they produce.
        self.macros(item.span, item.owner_id.def_id);
        intravisit::walk_item(self, item);
    }

    fn visit_stmt(&mut self, stmt: &'tcx hir::Stmt<'tcx>) {
        self.macros(stmt.span, stmt.hir_id.owner.def_id);
        intravisit::walk_stmt(self, stmt);
    }
}

impl<'tcx> Exporter<'tcx> {
    pub(super) fn xrefs(&mut self) {
        let tcx = self.tcx;
        let mut visitor = PathVisitor {
            tcx,
            exporter: self,
            seen: HashSet::new(),
            is_in_use: false,
        };
        tcx.hir_walk_toplevel_module(&mut visitor);
    }
}
