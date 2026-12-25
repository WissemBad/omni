pub mod mesh;
pub mod metric;
pub mod ops;
pub mod search;
pub mod util;

pub use glamx::DVec3;

use mesh::Mesh;
use metric::concavity_metric;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use search::Part;

/// Tolerance for the change in threshold between successive cuts at which to
/// give up, as no forward progress is being made.
const TOLERANCE_DIFF: f64 = 1e-10;

/// Successive cuts after which a part is accepted as it is.
const MAX_CUTS: usize = 8;

pub struct Config {
    /// The minimum acceptable concavity metric for an individual part to be
    /// accepted.
    pub threshold: f64,
    /// Use the exhaustive search instead of MCTS. Note that this is very slow,
    /// but is useful for debugging.
    pub exhaustive: bool,
    /// The number of iterations taken for each MCTS step which chooses a single
    /// slicing plane.
    pub mcts_iterations: usize,
    /// The depth of the MCTS, i.e. the number of lookahead moves when deciding
    /// on the next move.
    pub mcts_depth: usize,
    /// The exploration parameter for computing the upper confidence bound
    /// (UCB).
    pub mcts_exploration: f64,
    /// The number of discrete slices taken per axis at each node in the MCTS.
    pub mcts_grid_nodes: usize,
    /// A seed for the deterministic RNG.
    pub mcts_random_seed: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            threshold: 0.1,
            exhaustive: false,
            mcts_iterations: 150,
            mcts_depth: 3,
            mcts_exploration: f64::sqrt(2.0),
            mcts_grid_nodes: 20,
            mcts_random_seed: 0,
        }
    }
}

fn run_inner(input: Part, config: &Config, prev_cost: f64, cuts: usize) -> Vec<Part> {
    // Base case: the input mesh already meets the threshold, so no further
    // slicing is necessary.
    //
    // NOTE: We use the expensive concavity check here (includes the Hausdorff
    // distance calculation), whereas the inner loops will use the cheaper
    // approximation.
    let cost = concavity_metric(&input.mesh, &ops::convex_hull(&input.mesh), true);
    if cost < config.threshold || (cost - prev_cost).abs() < TOLERANCE_DIFF || cuts == MAX_CUTS {
        return vec![input];
    }

    // Debugging switch to enable exhaustive search mode.
    let search_fn = if config.exhaustive {
        search::exhaustive::run
    } else {
        search::mcts::run
    };

    // Can the requested tolerance be met by a single slice? If this is the
    // case, we short-circuit and take the proposed slice.
    //
    // The reason for this is that if we plan an n-slice sequence, perform the
    // first slice, and then the tolerance is met and we quit, then the
    // remaining (n - 1) slices will never be performed. Since the plan was only
    // optimal if all n slices were performed, performing only the first one
    // will most likely not be optimal and will give a bad result.
    if let Some(optimal_plane) = search::exhaustive::run(
        &input,
        &Config {
            mcts_depth: 1,
            ..*config
        },
    ) {
        let parts = input.slice(optimal_plane);
        let oneshot_cost = parts
            .iter()
            .map(|p| concavity_metric(&p.mesh, &ops::convex_hull(&p.mesh), true))
            .fold(0.0, f64::max);
        if !parts.is_empty() && oneshot_cost < config.threshold {
            return parts;
        }
    }

    // Further slicing is necessary. Run the tree search to find the slice plane
    // which maximizes the future reward and also refine a more precise plane.
    let optimal_plane = search_fn(&input, config).expect("no action");
    let parts = input.slice(optimal_plane);
    if parts.is_empty() {
        return vec![input];
    }

    // The input mesh is no longer required. Drop it to save on memory usage.
    drop(input);

    // PARALLEL: Continue slicing the results of this iteration. If the
    // components are within the threshold then the recursion will immediately
    // dead end. Otherwise, either side could generate any number of parts.
    parts
        .into_par_iter()
        .flat_map_iter(|p| run_inner(p, config, cost, cuts + 1))
        .collect()
}

pub fn run(input: Mesh, config: &Config) -> Vec<Mesh> {
    // Apply normalization so that the input is always centered and unit size.
    // Some algorithm parameters depend on the mesh scaling, so it's important
    // to normalize.
    let normalization_tfm = input.normalization_transform();
    let normalization_tfm_inv = normalization_tfm.inverse();
    let normalized_input = input.transform(&normalization_tfm);

    // Run the slicing algorithm.
    let output_parts: Vec<Part> = Part::components(normalized_input)
        .into_par_iter()
        .flat_map_iter(|p| run_inner(p, config, f64::INFINITY, 0))
        .collect();

    // Unapply the transform so the outputs part positions match the input.
    output_parts
        .into_iter()
        .map(|p| ops::convex_hull(&p.mesh).transform(&normalization_tfm_inv))
        .filter(|m| !m.is_empty())
        .collect()
}
