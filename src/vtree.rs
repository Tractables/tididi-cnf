//! Vtree construction for the compiler, and the descriptors of a formula's
//! independent components.
//!
//! A vtree is a binary tree whose leaves are the formula's variables. The
//! diagram the compiler builds follows its shape, so the vtree decides how
//! large the diagram grows. vitri builds every one, from a spec in its
//! [vtree grammar](https://github.com/Tractables/vitri/blob/main/docs/vtrees.md),
//! the one the binary's `--vtree` takes; `"portfolio"`, the default, builds a
//! catalog of candidates and keeps the best-scoring one.
//!
//! [`build_vtree`] builds one tree for the whole formula, and
//! [`build_vtree_with_components`] one per independent component as well when
//! the spec reads the formula's structure; [`VtreeOptions`] are the options of
//! one request. A component is a group of clauses that shares no variable with
//! the rest: [`Component`] names its clauses and variables, and
//! [`ComponentVtree`] pairs it with the tree built for it.
//!
//! Every construction asks vitri, and what it asks is decided here: the
//! selection context a request carries, the request itself and the conversion
//! of the trees that come back. The run's frontends (`crate::frontend`), which
//! have vitri build a vtree beside its preprocessing, use the same selection
//! context and conversion.

use std::borrow::Cow;
use std::sync::Arc;
use vitri::cnf::CnfFormula;
use tididi::vtree::{VarId, Vtree};

use crate::config::Config;
use crate::output::ChosenTree;
use crate::convert::{diagram_var, vtree_from_vitri};
use crate::Error;

/// The options of one vtree request.
///
/// The default ranks the candidates of a portfolio spec by how evenly they
/// spread the clauses over the tree, with no deadline. Nothing about the
/// construction is read from ambient state apart from vitri's `VITRI_*`
/// vtree-selection settings, which every build reads from the environment.
#[derive(Clone, Debug)]
pub struct VtreeOptions {
    pub(crate) peak_active: bool,
    pub(crate) deadline: Option<std::time::Instant>,
    /// The run's record of what its portfolio builds chose. Cloned options
    /// share it, so the builds of one run's cascade see one another; a fresh
    /// constructor starts an independent history.
    pub(crate) portfolio_history: PortfolioHistory,
    pub(crate) source_structure_profile: Option<vitri::score::StructureProfile>,
    /// The budget, in milliseconds, of vitri's implied-clause pass over the
    /// finished trees ([`VtreeBuild::implied`], [`Component::implied`]);
    /// `None` runs no pass. Set by [`Self::with_implied_clauses`].
    pub(crate) implicates_ms: Option<u64>,
    /// The run's time limit, which sizes the request's time fields
    /// ([`crate::budget::timed`]): `None`, the default, builds in the whole
    /// window up to [`Self::deadline`]; [`Self::with_run_settings`] sets the
    /// run's.
    pub(crate) time_limit_ms: Option<u64>,
    /// The vitri settings every request starts from: vitri's defaults, or
    /// the run's once [`Self::with_run_settings`] has set them. A request is
    /// a clone of them with only what the construction owns set over them
    /// (`vitri_vtree_build_config`), so a build after the frontend's keeps
    /// what the run asked of vitri, and shares with the frontend whatever
    /// vitri tracks across the clones of one config.
    pub(crate) vitri: vitri::RunConfig,
}

/// Clause-balance selection, no deadline, a fresh portfolio history.
impl Default for VtreeOptions {
    fn default() -> Self {
        Self {
            peak_active: false,
            deadline: None,
            portfolio_history: PortfolioHistory::default(),
            source_structure_profile: None,
            implicates_ms: None,
            time_limit_ms: None,
            vitri: vitri::RunConfig::default(),
        }
    }
}

impl VtreeOptions {
    /// Selection that ranks the candidates by their peak context width over
    /// every variable; the projected counts ask for it when there is a show
    /// set.
    pub fn by_peak_width() -> Self {
        Self {
            peak_active: true,
            ..Self::default()
        }
    }

    /// Stop construction at `deadline`. `None` leaves it unbounded. A build
    /// that reaches it still returns a vtree: the candidate under way gets one
    /// short attempt and the rest are not started.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Option<std::time::Instant>) -> Self {
        self.deadline = deadline;
        self
    }

    /// The run's portfolio history, the structure profile of its input, and
    /// the run's vitri settings and time limit ([`Self::with_run_settings`]).
    #[must_use]
    pub(crate) fn with_run_policy(mut self, config: &Config) -> Self {
        self.portfolio_history = config.portfolio_history.clone();
        self.source_structure_profile = config.source_structure_profile;
        self.with_run_settings(config)
    }

    /// Start every request from the run's vitri settings (`Config::vitri`),
    /// the ones its frontend starts from, rather than from vitri's defaults,
    /// under the run's time limit.
    #[must_use]
    pub(crate) fn with_run_settings(mut self, config: &Config) -> Self {
        self.vitri = config.vitri.clone();
        self.time_limit_ms = config.time_limit_ms;
        self
    }

    /// Have vitri find the clauses the formula implies over the finished
    /// trees, on the run's allowance
    /// ([`crate::frontend::request::implicates_ms`]), as the
    /// run's frontend does. A stage asks for it on the tree its main compile
    /// runs on, not on the trees it builds after a compile gives up.
    #[must_use]
    pub(crate) fn with_implied_clauses(mut self, config: &Config) -> Self {
        self.implicates_ms = config.vitri.implicates_ms;
        self
    }
}

/// What a build returns: the vtree over every variable of the formula, and
/// the component trees when the build split the formula.
#[derive(Clone, Debug)]
pub struct VtreeBuild {
    /// The vtree over the formula's variables `1..=num_vars`.
    pub root: Arc<Vtree>,
    /// One tree per independent component, when the spec reads the formula's
    /// structure and the formula has two or more components; `None` when the
    /// build did not split.
    /// [`ComponentPlan::from_components`](crate::compile::ComponentPlan::from_components)
    /// turns it into the plan [`compile_cnf`](crate::compile::compile_cnf)
    /// takes.
    pub components: Option<Vec<ComponentVtree>>,
    /// Clauses the formula implies, over its variables, which a compile of
    /// the whole formula on `root` conjoins after the formula's own
    /// (`conjoined`); a split build carries each component's on its
    /// [`Component`] instead. Empty unless vitri's implied-clause pass ran
    /// and found some.
    pub implied: Vec<vitri::cnf::Clause>,
    /// The marked gates of the formula this build is over, when vitri marked
    /// some and built the tree around them; a compile of that formula on
    /// `root` evaluates them ([`crate::compile`]'s gates).
    pub marks: Option<Arc<vitri::preprocess::GateMarks>>,
}

impl VtreeBuild {
    /// Attach freshly built trees to the run's engine as homes before any
    /// diagram is built on them ([`bound`]).
    pub(crate) fn bind(mut self, run: &crate::stage::Run<'_>) -> Self {
        let implied = self.implied.len()
            + self.components.iter().flatten().map(|c| c.component.implied.len()).sum::<usize>();
        if implied > 0 {
            eprintln!("[vtree] implied clauses: {implied}");
        }
        let sums = run.config.mode.counts_unweighted();
        self.root = bound(run.eng, Arc::unwrap_or_clone(self.root), sums);
        self.components = self.components.map(|components| {
            components.into_iter().map(|mut component| {
                component.vtree = bound(run.eng, Arc::unwrap_or_clone(component.vtree), sums);
                component
            }).collect()
        });
        self
    }

    /// `formula`, the formula this build is over, with [`Self::implied`]
    /// after its own clauses: what a compile on `root` with no split
    /// compiles. The models are the same.
    pub(crate) fn conjoined<'f>(&self, formula: &'f CnfFormula) -> Cow<'f, CnfFormula> {
        if self.implied.is_empty() {
            return Cow::Borrowed(formula);
        }
        let clauses = formula.clauses().iter().chain(&self.implied).cloned().collect();
        Cow::Owned(CnfFormula::new(formula.num_vars(), clauses).expect("implied clauses name only the formula's variables"))
    }
}

/// `vtree` attached to `engine` as a home, counted when its diagrams are
/// summed out without weights ([`crate::compile::home_for`]).
pub(crate) fn bound(engine: &tididi::Engine, vtree: Vtree, sums: bool) -> Arc<Vtree> {
    let home = crate::compile::home_for(engine, vtree, None, sums).expect("an unweighted home is always made");
    Arc::clone(&home)
}

/// An independent component of a formula: its clauses, and the formula
/// variables it renumbers.
///
/// A component is compiled as a formula of its own over the local variables
/// `1..=k`, `k` being `local_to_global.len()`: local variable `i + 1` stands
/// for the formula variable `local_to_global[i]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    /// The component's clauses, as indices into the formula's clauses.
    pub clause_indices: Vec<usize>,
    /// The formula variable of each local variable, ascending: entry `i` is
    /// the one local variable `i + 1` stands for.
    pub local_to_global: Vec<VarId>,
    /// Clauses the component's own clauses imply, over its local variables,
    /// which its compile conjoins after them. They change no model of the
    /// component, only how small its diagram stays on the way.
    pub implied: Vec<vitri::cnf::Clause>,
}

impl Component {
    /// The component of `formula` whose clauses are `clause_indices`.
    pub(crate) fn from_clauses(formula: &CnfFormula, clause_indices: Vec<usize>) -> Self {
        let local_to_global = formula
            .component_vars(&clause_indices)
            .into_iter()
            .map(diagram_var)
            .collect();
        Self { clause_indices, local_to_global, implied: Vec::new() }
    }
}

/// A component and the vtree built for it, whose leaves are the component's
/// local variables.
#[derive(Clone, Debug)]
pub struct ComponentVtree {
    /// The vtree over the local variables `1..=component.local_to_global.len()`.
    pub vtree: Arc<Vtree>,
    /// The clauses and variables the vtree is for.
    pub component: Component,
}

/// Accept a spec of vitri's vtree grammar, the one `--vtree` takes.
pub(crate) fn validate_vtree_spec(spec: &str) -> Result<(), Error> {
    vitri::spec::validate_vtree_spec(spec).map_err(|error| Error::VtreeSpec(error.to_string()))
}

/// What `vitri::spec::SelectionRecord::winning_spec` says of a tree vitri
/// learned from sampled models.
const MODEL_ORDER: &str = "model-order";

/// What the run's portfolio builds chose: the winner of the last build that
/// selected one, with the wall vitri spent on its learned tree. Clones share
/// it, so every vtree request of one run records into one history.
#[derive(Clone, Debug, Default)]
pub(crate) struct PortfolioHistory(std::rc::Rc<std::cell::RefCell<Option<ChosenTree>>>);

impl PortfolioHistory {
    /// Take `built`'s winner when a portfolio selected one: the last
    /// component's tree selected on its scores, or `model-order` when a
    /// learned tree replaced one, with the learned tree's time
    /// (`VtreeBuild::learned_ms`), taken or not.
    pub(crate) fn record(&self, built: &vitri::component::VtreeBuild) {
        let mut last = self.0.borrow_mut();
        if let Some(spec) =
            built.selections.iter().rev().find(|s| s.scores.is_some()).and_then(|s| s.winning_spec.clone())
        {
            *last = Some(ChosenTree { spec, learned_ms: None });
        }
        if let Some(ms) = built.learned_ms {
            if built.selections.iter().any(|s| s.winning_spec.as_deref() == Some(MODEL_ORDER)) {
                *last = Some(ChosenTree { spec: MODEL_ORDER.to_owned(), learned_ms: Some(ms) });
            } else if let Some(tree) = last.as_mut() {
                tree.learned_ms = Some(ms);
            }
        }
    }

    /// The winner of the last portfolio build; `None` when no portfolio ran.
    pub(crate) fn last_winner(&self) -> Option<ChosenTree> {
        self.0.borrow().clone()
    }
}

/// The construction family a vtree spec names, its text before any
/// parameters: `hypergraph-bisect` for `hypergraph-bisect:imbalance=0.40`. A
/// parameter that names another construction
/// (`flowcutter-primal:binarize=hypergraph-bisect`) stays a parameter.
pub(crate) fn spec_family(spec: &str) -> &str {
    spec.split_once(':').map_or(spec, |(family, _)| family)
}

/// The vitri request for one construction of `spec` under `options`: a clone
/// of [`VtreeOptions::vitri`] with the construction's own settings over it
/// and the time fields of the run's limit ([`crate::budget::timed`]): under a
/// limit, the construction's work budget, with `options.deadline` as the
/// backstop; without one, all of the caller's window up to the deadline.
///
/// `spec` goes to vitri as written; the caller supplies every policy that has
/// a vitri representation. A learned tree replaces only a portfolio tree, so
/// a build of any other spec, such as the bisection retry's, asks for none:
/// vitri would refuse the run's `VITRI_MODEL_ORDER_PERCENT` there.
fn vitri_vtree_build_config(
    options: &VtreeOptions,
    spec: &str,
    components: vitri::config::ComponentPolicy,
) -> vitri::RunConfig {
    let mut config = vitri::RunConfig {
        implicates_ms: options.implicates_ms,
        vtree_spec: spec.to_owned(),
        components,
        candidates: 1,
        ..crate::budget::timed(&options.vitri, options.time_limit_ms, options.deadline)
    };
    if spec_family(spec) != "portfolio" {
        config.model_order_percent = None;
    }
    config
}

/// Translate the caller's [`VtreeOptions`] into vitri's selection context.
fn vitri_selection_ctx(ctx: &VtreeOptions) -> vitri::decompose::SelectionCtx {
    match ctx.peak_active {
        true => vitri::decompose::SelectionCtx::peak(),
        false => vitri::decompose::SelectionCtx::plain(),
    }
}

/// The selection context for `ctx` with the `VITRI_*` selection settings
/// applied: every construction's, standalone or in a frontend.
pub(crate) fn resolve_vitri_selection_ctx(
    ctx: &VtreeOptions,
) -> Result<vitri::decompose::SelectionCtx, vitri::VitriError> {
    vitri_selection_ctx(ctx).with_env_defaults()
}

/// Convert one vitri construction result into this crate's types.
///
/// Both standalone construction and the whole-run frontend use this exact
/// conversion, so component numbering and tree ownership cannot drift between
/// the two entry points.
pub(crate) fn vtree_build_from_vitri(built: vitri::component::VtreeBuild) -> VtreeBuild {
    let vitri::component::VtreeBuild {
        vtree,
        components,
        selections: _,
        candidate_sets: _,
        limits: _,
        cached_components: _,
        // A frontend adds it to the run's vtree time; a stage times its own
        // builds (`work::BudgetedWork`).
        construction_ms: _,
        // Read by `PortfolioHistory::record`.
        learned_ms: _,
        implied_clauses,
        ..
    } = built;

    // One set per component, or one for the whole formula when it did not
    // split; empty sets when the pass did not run.
    let mut implied_clauses = implied_clauses.into_iter();
    let components = components.map(|components| {
        components
            .into_iter()
            .map(|component| ComponentVtree {
                vtree: Arc::new(vtree_from_vitri(&component.vtree)),
                component: Component {
                    clause_indices: component.clause_indices,
                    local_to_global: component
                        .local_to_outer
                        .into_iter()
                        .map(diagram_var)
                        .collect(),
                    implied: implied_clauses.next().unwrap_or_default(),
                },
            })
            .collect()
    });
    let implied = if components.is_none() { implied_clauses.next().unwrap_or_default() } else { Vec::new() };

    VtreeBuild { root: Arc::new(vtree_from_vitri(&vtree)), components, implied, marks: None }
}

/// Every standalone construction goes through here, so its selection context
/// is resolved in one place. vitri validates `spec`.
fn build(
    formula: &CnfFormula,
    spec: &str,
    options: &VtreeOptions,
    components: vitri::config::ComponentPolicy,
) -> Result<VtreeBuild, Error> {
    let selection = resolve_vitri_selection_ctx(options)
        .map_err(|error| Error::Environment(error.to_string()))?;
    // A deadline that has already passed is vitri's to answer, the same way it
    // answers one that passes mid-build: the first candidate gets one short
    // attempt and the rest are never started, so the build still returns a
    // vtree and the compile behind it decides against the wall.
    let config = vitri_vtree_build_config(options, spec, components);
    vitri::component::build_vtree(formula, &config, &selection)
        .map(|built| {
            options.portfolio_history.record(&built);
            vtree_build_from_vitri(built)
        })
        .map_err(|error| Error::VtreeSpec(format!("vtree construction for {spec:?} failed: {error}")))
}

/// Build one vtree for the whole formula from a spec, such as `"portfolio"`.
///
/// # Errors
///
/// - [`Error::VtreeSpec`]: `spec` is not a spec of vitri's grammar, or the
///   construction failed, as it does for a formula with no variables.
/// - [`Error::Environment`]: a `VITRI_*` vtree-selection setting in the
///   environment is invalid.
pub fn build_vtree(formula: &CnfFormula, spec: &str, options: &VtreeOptions) -> Result<Arc<Vtree>, Error> {
    Ok(build(formula, spec, options, vitri::config::ComponentPolicy::Whole)?.root)
}

/// Build a vtree for a formula from a spec, and one per independent component
/// when the spec reads the formula's structure and the formula has two or
/// more components.
///
/// [`VtreeOptions::default`] ranks a portfolio's candidates by clause balance;
/// [`VtreeOptions::by_peak_width`] by their peak context width over every
/// variable.
///
/// # Errors
///
/// As [`build_vtree`].
pub fn build_vtree_with_components(
    formula: &CnfFormula,
    spec: &str,
    options: &VtreeOptions,
) -> Result<VtreeBuild, Error> {
    build(formula, spec, options, vitri::config::ComponentPolicy::Split)
}

/// A stage's reading of a construction that failed: it says why on stderr
/// and gives up, as a compile that stops does, so the stage's own fallback
/// runs. A panic instead would reach the recovery around the compile, which
/// takes any panic for a refused allocation and splits the formula.
pub(crate) fn built_or_give_up<T>(built: Result<T, Error>) -> Option<T> {
    built.map_err(|error| eprintln!("[vtree] gave up: {error}")).ok()
}

/// The components a streaming compile on `spec` takes `formula` in, as
/// [`build_vtree_with_components`] splits it.
///
/// Empty for a formula with no clauses; for a spec vitri builds from the
/// formula's structure ([`vitri::spec::is_structural_spec`]), whose formula
/// splits into two or more independent components, one per component;
/// otherwise the whole formula as one. `spec` is one the run has validated.
pub(crate) fn split_components(formula: &CnfFormula, spec: &str) -> Vec<Component> {
    if formula.clauses().is_empty() {
        return vec![];
    }

    let structural = vitri::spec::is_structural_spec(spec).expect("the run validated its vtree spec");
    if structural
        && let Some(groups) = formula.detect_components()
    {
        eprintln!("[vtree] {} independent components", groups.len());
        return groups
            .into_iter()
            .map(|clause_indices| Component::from_clauses(formula, clause_indices))
            .collect();
    }

    vec![whole_formula_component(formula)]
}

/// The whole formula as one component, with the identity variable map.
pub(crate) fn whole_formula_component(formula: &CnfFormula) -> Component {
    Component {
        clause_indices: (0..formula.clauses().len()).collect(),
        local_to_global: (1..=formula.num_vars()).map(VarId).collect(),
        implied: Vec::new(),
    }
}

#[cfg(test)]
#[path = "tests/vtree.rs"]
mod tests;
