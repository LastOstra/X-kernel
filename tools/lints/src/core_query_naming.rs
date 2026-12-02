// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Enforces CG-050 core query API naming in `drivers/**`.
//!
//! Hard gate (Deny): a new public query function/method must not carry the
//! `_snapshot` suffix — the family the guideline retires (R3). Baseline
//! entries (the existing stock, awaiting the M3-② rename ticket) are
//! exempted from every rule below.
//!
//! Advisory layer (Warn, never fails `make dylint`): names containing
//! `snapshot` in any other position (closes the prefix/infix gap), R1
//! (point-in-time collection of strong owners should read `live_*`) and
//! R2 (point-in-time plain records should read `*_records`). The advisory
//! layer stays Warn because the "plain value record" half of R2 is not
//! statically decidable; upgrading it is a separate ticket (design doc
//! cg050-naming-lint-design.md §2).

use std::{
    collections::BTreeSet,
    env, fs,
    path::PathBuf,
    sync::Mutex,
};

use rustc_ast::{AssocItem, AttrStyle, Attribute, Item as AstItem, MetaItemInner, MetaItemKind};
use rustc_hir::{HirId, ImplItem, Item, TraitItem, def::DefKind};
use rustc_lint::{
    EarlyContext, EarlyLintPass, LateContext, LateLintPass, LintStore,
};
use rustc_middle::ty::{self, Ty};
use rustc_span::{Span, Symbol, sym};

rustc_session::declare_lint! {
    /// Detects new public query functions/methods under `drivers/` whose
    /// name ends in `_snapshot` (CG-050 R3). The stock is exempted
    /// through docs/code-guidelines/CG-050-baseline.txt until the M3-②
    /// rename ticket drains it.
    pub CORE_QUERY_NAMING,
    Deny,
    "public query API under drivers/ uses the retired `_snapshot` suffix"
}

rustc_session::declare_lint! {
    /// Advisory half of CG-050: `snapshot` in a non-suffix position, or a
    /// point-in-time collection of strong owners not named `live_*` (R1),
    /// or a point-in-time record collection not named `*_records` (R2).
    /// Warn level by design — see the module docs.
    pub CORE_QUERY_NAMING_ADVISORY,
    Warn,
    "public query API under drivers/ may violate the CG-050 naming conventions"
}

/// Spans of `cfg(test)`/`cfg(unittest)`-gated AST items, collected before
/// expansion (Gate A gap A): cfg attributes do NOT survive into HIR, so a
/// Late-only parent walk can never see them — the dylint driver compiles
/// with `--cfg unittest`, the gated modules are live in HIR, and only a
/// pre-expansion sweep can mark them. Same two-pass shape as
/// std_box_in_kernel_tests.
type TestScopes = std::sync::Arc<std::sync::Mutex<Vec<Span>>>;

struct CollectTestScopes(TestScopes);

rustc_session::impl_lint_pass!(CollectTestScopes => []);

fn is_test_cfg(attribute: &Attribute) -> bool {
    attribute.style == AttrStyle::Outer
        && attribute.has_name(sym::cfg)
        && attribute
            .meta_item_list()
            .is_some_and(|items| items.iter().any(cfg_wants_test))
}

fn cfg_wants_test(item: &MetaItemInner) -> bool {
    if item.has_name(sym::test) || item.has_name(Symbol::intern("unittest")) {
        return true;
    }
    let MetaItemInner::MetaItem(meta) = item else {
        return false;
    };
    let MetaItemKind::List(items) = &meta.kind else {
        return false;
    };
    if meta.has_name(sym::all) {
        items.iter().any(cfg_wants_test)
    } else if meta.has_name(sym::any) {
        !items.is_empty() && items.iter().all(cfg_wants_test)
    } else {
        false
    }
}

impl EarlyLintPass for CollectTestScopes {
    fn check_item(&mut self, _: &EarlyContext<'_>, item: &AstItem) {
        if item.attrs.iter().any(is_test_cfg) {
            self.0.lock().expect("scope lock").push(item.span);
        }
    }
    fn check_impl_item(&mut self, _: &EarlyContext<'_>, item: &AssocItem) {
        if item.attrs.iter().any(is_test_cfg) {
            self.0.lock().expect("scope lock").push(item.span);
        }
    }
    fn check_trait_item(&mut self, _: &EarlyContext<'_>, item: &AssocItem) {
        if item.attrs.iter().any(is_test_cfg) {
            self.0.lock().expect("scope lock").push(item.span);
        }
    }
}

/// Baseline load state, resolved once per lint instantiation.
enum Baseline {
    /// Keys exempted from every rule.
    Loaded(BTreeSet<String>),
    /// Dump mode: collect hit keys instead of diagnosing (CG050_EMIT_BASELINE).
    Emitting,
    /// The baseline file could not be found; one loud error, then silence
    /// (D-CG050-3: never spray per-item denials for a broken config).
    Missing { reported: bool, probed: Vec<PathBuf> },
}

struct CoreQueryNaming {
    baseline: Mutex<Baseline>,
    test_scopes: TestScopes,
}

rustc_session::impl_lint_pass!(CoreQueryNaming => [CORE_QUERY_NAMING, CORE_QUERY_NAMING_ADVISORY]);

/// Dump-mode file prefix; the crate name is appended so parallel rustc
/// invocations never clobber each other (Gate A P1-3: one shared file
/// meant "last crate wins", silently dropping every other crate's keys —
/// the all-kdevice stock made that luck look like design).
/// `make cg050-baseline` merges CG-050-baseline.generated.*.txt.
const EMIT_PREFIX: &str = "CG-050-baseline.generated.";

fn baseline_file_candidates() -> Vec<PathBuf> {
    let mut probes = Vec::new();
    // 1. Explicit injection (xkmake / CI set this; the facts_export channel
    //    precedent).
    if let Ok(path) = env::var("CG050_BASELINE") {
        probes.push(PathBuf::from(path));
    }
    // 2. Walk up from the manifest dir — runtime env when cargo drives the
    //    compilation, else this lint crate's own compile-time manifest
    //    (tools/lints), which always resolves to the same workspace root.
    for manifest in [env::var("CARGO_MANIFEST_DIR").ok(), Some(env!("CARGO_MANIFEST_DIR").to_owned())].into_iter().flatten() {
        let mut dir = PathBuf::from(manifest);
        loop {
            probes.push(dir.join("docs/code-guidelines/CG-050-baseline.txt"));
            if !dir.pop() {
                break;
            }
        }
    }
    probes
}

fn load_baseline() -> Baseline {
    if env::var_os("CG050_EMIT_BASELINE").is_some() {
        return Baseline::Emitting;
    }
    let probes = baseline_file_candidates();
    for path in &probes {
        if let Ok(text) = fs::read_to_string(path) {
            let keys = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(str::to_owned)
                .collect();
            return Baseline::Loaded(keys);
        }
    }
    Baseline::Missing {
        reported: false,
        probed: probes,
    }
}

pub(crate) fn register(store: &mut LintStore) {
    let scopes: TestScopes = std::sync::Arc::default();
    let collected = scopes.clone();
    store.register_pre_expansion_pass(move || Box::new(CollectTestScopes(collected.clone())));
    store.register_late_pass(move |_| {
        Box::new(CoreQueryNaming {
            baseline: Mutex::new(load_baseline()),
            test_scopes: scopes.clone(),
        })
    });
}

/// The four strong-owner markers R1 looks for inside a returned collection
/// (D-CG050-4: Rc excluded — it does not exist in the kernel domain).
const STRONG_OWNERS: [&str; 4] = ["Arc", "KBox", "Box", "NonNull"];

fn is_drivers_path(cx: &LateContext<'_>, span: rustc_span::Span) -> bool {
    let file = cx.tcx.sess.source_map().lookup_source_file(span.lo());
    let rustc_span::FileName::Real(ref real) = file.name else {
        return false;
    };
    let Some(path) = real.local_path() else {
        return false;
    };
    let components: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    // Any path component `drivers`, and never a test file (ut-tests dirs or
    // unittest-gated code — the gate targets the public API surface).
    components.iter().any(|c| c == "drivers") && !components.iter().any(|c| c == "ut-tests")
}

/// `cfg(test)` / `cfg(unittest)` gated items are not public API. The gate
/// is decided by span containment against the pre-expansion sweep
/// (`CollectTestScopes`): cfg attributes never reach HIR, so this is the
/// only sound shape (Gate A gap A; kclass's `#[cfg(unittest)] pub mod
/// test_hooks` is the real-world form this must silence).
fn is_test_gated(test_scopes: &TestScopes, span: Span) -> bool {
    let Ok(scopes) = test_scopes.lock() else {
        return false;
    };
    scopes.iter().any(|scope| scope.contains(span))
}

/// Fully qualified baseline key: `crate::path::Type::method` for methods,
/// `crate::path::fn_name` for free functions (D-CG050-3 key extension).
fn baseline_key(cx: &LateContext<'_>, def_id: rustc_hir::def_id::DefId) -> String {
    // Crate-qualified: `def_path_str` omits the crate name for local
    // items, and two driver crates could otherwise collide on the same
    // module::Type::method tail.
    format!(
        "{}::{}",
        cx.tcx.crate_name(def_id.krate),
        cx.tcx.def_path_str(def_id)
    )
}

/// Peels one collection layer (Vec/slice/iterator-shaped Adt) and reports
/// whether the element type mentions a strong owner. Returns None when the
/// shape is unrecognised — the advisory layer stays silent rather than
/// guessing (design §2: 宁漏不假阳).
fn collection_element_strong_owner(cx: &LateContext<'_>, ty: Ty<'_>) -> Option<bool> {
    // Gate A nit 7: the old is_slice arm was a tautology on the Vec path
    // and never saw a real slice; slices/arrays/refs are peeled now.
    match ty.kind() {
        ty::Adt(adt, args) => {
            let path = cx.tcx.def_path_str(adt.did());
            if path == "alloc::vec::Vec" || path == "std::vec::Vec" {
                Some(type_mentions_strong_owner(cx, args.type_at(0)))
            } else {
                None
            }
        }
        ty::Slice(element) | ty::Array(element, _) => {
            Some(type_mentions_strong_owner(cx, *element))
        }
        ty::Ref(_, inner, _) => collection_element_strong_owner(cx, *inner),
        _ => None,
    }
}

fn type_mentions_strong_owner(cx: &LateContext<'_>, ty: Ty<'_>) -> bool {
    match ty.kind() {
        ty::Adt(adt, args) => {
            let leaf = cx.tcx.item_name(adt.did());
            if STRONG_OWNERS.iter().any(|owner| leaf.as_str() == *owner) {
                return true;
            }
            args.types().any(|inner| type_mentions_strong_owner(cx, inner))
        }
        ty::Ref(_, inner, _) => type_mentions_strong_owner(cx, *inner),
        _ => false,
    }
}


impl<'tcx> LateLintPass<'tcx> for CoreQueryNaming {
    fn check_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx Item<'tcx>) {
        let def_id = item.owner_id.to_def_id();
        if cx.tcx.def_kind(def_id) != DefKind::Fn || !cx.tcx.visibility(def_id).is_public() {
            return;
        }
        self.check_fn_common(cx, item.hir_id(), def_id, MethodHost::Free);
    }

    fn check_impl_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx ImplItem<'tcx>) {
        let def_id = item.owner_id.to_def_id();
        if cx.tcx.def_kind(def_id) != DefKind::AssocFn || !cx.tcx.visibility(def_id).is_public() {
            return;
        }
        // Inherent method of a public type (P0: methods are the majority of
        // the stock — 15/25 in the inventory). Trait-impl methods are
        // SKIPPED (Gate A P1-2): their names are locked by the trait
        // declaration, which check_trait_item already owns — denying the
        // impl would be an unfixable false positive at every new impl of a
        // legacy-named trait. Naming responsibility lives at the trait
        // declaration and inherent impls only.
        let parent = cx.tcx.parent(def_id);
        let host_public = match cx.tcx.def_kind(parent) {
            DefKind::Impl {
                of_trait: true, ..
            } => false,
            DefKind::Impl { .. } => {
                let self_ty = cx.tcx.type_of(parent).instantiate_identity();
                self_type_is_public(cx, self_ty)
            }
            _ => false,
        };
        if !host_public {
            return;
        }
        self.check_fn_common(cx, item.hir_id(), def_id, MethodHost::Inherent);
    }

    fn check_trait_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx TraitItem<'tcx>) {
        let def_id = item.owner_id.to_def_id();
        if cx.tcx.def_kind(def_id) != DefKind::AssocFn {
            return;
        }
        // Trait methods inherit the trait's visibility.
        let parent = cx.tcx.parent(def_id);
        if !matches!(cx.tcx.def_kind(parent), DefKind::Trait)
            || !cx.tcx.visibility(parent).is_public()
        {
            return;
        }
        self.check_fn_common(cx, item.hir_id(), def_id, MethodHost::Trait);
    }

    fn check_crate_post(&mut self, cx: &LateContext<'tcx>) {
        // Dump mode: write the collected keys once, sorted.
        let mut guard = self.baseline.lock().expect("lint state lock");
        if let Baseline::Emitting = &*guard {
            if let Ok(keys) = DUMP_KEYS.lock() {
                let crate_name = cx
                    .tcx
                    .crate_name(rustc_span::def_id::LOCAL_CRATE)
                    .to_string();
                let path = format!("{EMIT_PREFIX}{crate_name}.txt");
                let mut merged: BTreeSet<String> = keys.iter().cloned().collect();
                // Fold in this crate's previous dump when present: an
                // incremental recompile only visits changed crates, and
                // losing untouched crates' keys would shrink the baseline.
                if let Ok(existing) = fs::read_to_string(&path) {
                    for line in existing.lines() {
                        let line = line.trim();
                        if !line.is_empty() && !line.starts_with('#') {
                            merged.insert(line.to_owned());
                        }
                    }
                }
                if !merged.is_empty() {
                    let text = merged
                        .iter()
                        .map(|key| format!("{key}\n"))
                        .collect::<String>();
                    if let Err(error) = fs::write(&path, text) {
                        cx.tcx.sess.dcx().warn(format!(
                            "CG050: failed to write baseline dump {path}: {error}"
                        ));
                    }
                }
            }
        }
        // Missing baseline: report once here if nothing reported it inline.
        if let Baseline::Missing { reported, probed } = &mut *guard
            && !*reported
        {
            *reported = true;
            cx.tcx.sess.dcx().err(missing_baseline_message(probed));
        }
    }
}

fn missing_baseline_message(probed: &[PathBuf]) -> String {
    let probed_list = probed
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "CG050: baseline not found, probed: [{probed_list}] — set CG050_BASELINE \
         or provide docs/code-guidelines/CG-050-baseline.txt (fail-closed: \
         the lint cannot distinguish stock from new violations)"
    )
}

#[derive(Clone, Copy)]
enum MethodHost {
    Free,
    Inherent,
    Trait,
}

/// Dump-mode collector (process-wide; the lint pass is per-crate).
static DUMP_KEYS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn self_type_is_public(cx: &LateContext<'_>, ty: Ty<'_>) -> bool {
    match ty.kind() {
        ty::Adt(adt, _) => cx.tcx.visibility(adt.did()).is_public(),
        _ => false,
    }
}

impl CoreQueryNaming {
    fn check_fn_common(
        &self,
        cx: &LateContext<'_>,
        hir_id: HirId,
        def_id: rustc_hir::def_id::DefId,
        _host: MethodHost,
    ) {
        let ident = cx.tcx.item_name(def_id);
        let span = cx.tcx.def_span(def_id);
        if !is_drivers_path(cx, span) || is_test_gated(&self.test_scopes, span) {
            return;
        }
        let name = ident.as_str();
        if !name.contains("snapshot") {
            // Without any `snapshot` token the live_/_records conventions
            // have nothing to rename from; scanning every collection-
            // returning fn would drown the advisory signal (design §2).
            return;
        }
        let key = baseline_key(cx, def_id);
        {
            let mut guard = self.baseline.lock().expect("lint state lock");
            match &mut *guard {
                Baseline::Loaded(keys) => {
                    if keys.contains(&key) {
                        return; // stock, exempted until M3-② drains it
                    }
                }
                Baseline::Emitting => {
                    drop(guard);
                    if let Ok(mut keys) = DUMP_KEYS.lock() {
                        keys.push(key);
                    }
                    return;
                }
                Baseline::Missing { reported, probed } => {
                    if !*reported {
                        *reported = true;
                        cx.tcx.sess.dcx().span_err(span, missing_baseline_message(probed));
                    }
                    return;
                }
            }
        }

        if name.ends_with("_snapshot") {
            // R3 — the hard gate.
            cx.tcx.node_span_lint(CORE_QUERY_NAMING, hir_id, span, |diag| {
                diag.primary_message(
                    "public query API must not use the retired `_snapshot` suffix",
                );
                diag.help(
                    "name it `live_*` for strong-owner point-in-time collections (R1) \
                     or `*_records` for plain-value records (R2); existing stock \
                     belongs in docs/code-guidelines/CG-050-baseline.txt until M3-② \
                     renames it; see docs/code-guidelines/CG-050-core-query-naming.md",
                );
            });
            return;
        }
        // Advisory: non-suffix `snapshot` (prefix/infix gap, D-CG050-4).
        let mut notes = vec![format!(
            "`snapshot` appears in a non-suffix position ({name}); the convention family \
             is `live_*` (strong owners) / `*_records` (plain values)"
        )];
        let sig = cx.tcx.fn_sig(def_id).instantiate_identity().skip_binder();
        if let Some(strong) = collection_element_strong_owner(cx, sig.output()) {
            if strong && !name.starts_with("live_") {
                notes.push(
                    "R1: returns a point-in-time collection holding strong owners — \
                     prefer the `live_` prefix"
                        .to_owned(),
                );
            } else if !strong && !name.ends_with("_records") {
                notes.push(
                    "R2: returns a point-in-time plain-value collection — prefer the \
                     `_records` suffix"
                        .to_owned(),
                );
            }
        }
        cx.tcx
            .node_span_lint(CORE_QUERY_NAMING_ADVISORY, hir_id, span, |diag| {
                diag.primary_message("CG-050 advisory");
                diag.help(notes.join("; "));
            });
    }
}

#[cfg(test)]
mod tests {
    /// UI fixture: the entry file lives outside any `drivers/` component
    /// (negative control for the path filter) and pulls in the fixture that
    /// DOES sit under a `drivers/` path component (positive cases). The
    /// lint's path filter keys on a `drivers` path component, so the
    /// positive fixture is written to `drivers/probe.inc` via
    /// run_ui_with_files — without that, every positive case would be
    /// silently filtered out (the self-referential trap called out in the
    /// design review).
    // The compile-flags header compiles the fixture WITH --cfg unittest
    // (Gate A gap A): without it the cfg(unittest) module in probe.inc is
    // stripped before HIR and the parent-chain walk would be tested
    // against nothing. --check-cfg keeps unexpected_cfgs quiet.
    const SOURCE: &str = r#"// compile-flags: --cfg unittest --check-cfg=cfg(unittest)

#[path = "drivers/probe.inc"]
mod probe;

fn main() {}

// Outside a drivers/ path component: never diagnosed (negative control).
pub fn outside_snapshot() -> u32 {
    0
}
"#;

    const PROBE: &str = r#"
use std::sync::Arc;

// R3 hard gate: free function, suffix form.
pub fn device_snapshot() -> u32 {
    //~^ ERROR: public query API must not use the retired `_snapshot` suffix
    0
}

// R3 hard gate: method form (P0 — the majority of the stock).
pub struct Registry;
impl Registry {
    pub fn drivers_snapshot(&self) -> u32 {
        //~^ ERROR: public query API must not use the retired `_snapshot` suffix
        0
    }
}

// Private: never diagnosed.
fn private_snapshot() -> u32 {
    0
}

// Stock-shaped name, diagnosed here because the baseline key is
// crate-qualified: the committed baseline exempts `kdevice::...` keys,
// while this fixture compiles as crate `core_query_naming` — its key can
// never match. In-baseline silence is proven at the repo level instead:
// `make dylint` over the real tree is green with the 14 stock keys
// present (and would deny each of them if the baseline load broke).
pub fn bus_infos_snapshot() -> u32 {
    //~^ ERROR: public query API must not use the retired `_snapshot` suffix
    0
}

// Advisory: prefix form (the D-CG050-4 gap).
pub fn snapshot_all() -> u32 {
    //~^ WARN: CG-050 advisory
    0
}

// P1-1 negative control: everything inside a cfg(unittest)-gated module
// is test scaffolding, never diagnosed (dylint compiles WITH --cfg
// unittest, so this mod is live in HIR — the parent-chain walk is what
// keeps it silent).
#[cfg(unittest)]
pub mod test_hooks {
    pub fn state_snapshot() -> u32 {
        0
    }
}

// P1-2 negative control: a trait-impl method's name is locked by the
// trait declaration; only the declaration site carries naming
// responsibility (checked once, via check_trait_item).
pub trait Legacy {
    fn legacy_snapshot(&self) -> u32;
    //~^ ERROR: public query API must not use the retired `_snapshot` suffix
}
pub struct LegacyImpl;
impl Legacy for LegacyImpl {
    fn legacy_snapshot(&self) -> u32 {
        0
    }
}

// Advisory: R1 strong-owner collection, non-suffix name — Warn with the
// R1 note (the deny gate is suffix-only by D-CG050-4).
pub fn device_snapshot_vec() -> Vec<Arc<Registry>> {
    //~^ WARN: CG-050 advisory
    Vec::new()
}
"#;

    const STDERR: &str = r#"error: public query API must not use the retired `_snapshot` suffix
  --> $DIR/drivers/probe.inc:5:1
   |
LL | pub fn device_snapshot() -> u32 {
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: name it `live_*` for strong-owner point-in-time collections (R1) or `*_records` for plain-value records (R2); existing stock belongs in docs/code-guidelines/CG-050-baseline.txt until M3-② renames it; see docs/code-guidelines/CG-050-core-query-naming.md
   = note: `#[deny(core_query_naming)]` on by default

error: public query API must not use the retired `_snapshot` suffix
  --> $DIR/drivers/probe.inc:13:5
   |
LL |     pub fn drivers_snapshot(&self) -> u32 {
   |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: name it `live_*` for strong-owner point-in-time collections (R1) or `*_records` for plain-value records (R2); existing stock belongs in docs/code-guidelines/CG-050-baseline.txt until M3-② renames it; see docs/code-guidelines/CG-050-core-query-naming.md

error: public query API must not use the retired `_snapshot` suffix
  --> $DIR/drivers/probe.inc:30:1
   |
LL | pub fn bus_infos_snapshot() -> u32 {
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: name it `live_*` for strong-owner point-in-time collections (R1) or `*_records` for plain-value records (R2); existing stock belongs in docs/code-guidelines/CG-050-baseline.txt until M3-② renames it; see docs/code-guidelines/CG-050-core-query-naming.md

warning: CG-050 advisory
  --> $DIR/drivers/probe.inc:36:1
   |
LL | pub fn snapshot_all() -> u32 {
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: `snapshot` appears in a non-suffix position (snapshot_all); the convention family is `live_*` (strong owners) / `*_records` (plain values)
   = note: `#[warn(core_query_naming_advisory)]` on by default

error: public query API must not use the retired `_snapshot` suffix
  --> $DIR/drivers/probe.inc:56:5
   |
LL |     fn legacy_snapshot(&self) -> u32;
   |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: name it `live_*` for strong-owner point-in-time collections (R1) or `*_records` for plain-value records (R2); existing stock belongs in docs/code-guidelines/CG-050-baseline.txt until M3-② renames it; see docs/code-guidelines/CG-050-core-query-naming.md

warning: CG-050 advisory
  --> $DIR/drivers/probe.inc:68:1
   |
LL | pub fn device_snapshot_vec() -> Vec<Arc<Registry>> {
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: `snapshot` appears in a non-suffix position (device_snapshot_vec); the convention family is `live_*` (strong owners) / `*_records` (plain values); R1: returns a point-in-time collection holding strong owners — prefer the `live_` prefix

error: aborting due to 4 previous errors; 2 warnings emitted

"#;

    #[test]
    fn ui() {
        crate::testing::run_ui_with_files(
            "core_query_naming",
            SOURCE,
            STDERR,
            &[],
            &[("drivers/probe.inc", PROBE)],
        );
    }
}
