# miniacd (vendored)

Approximate convex decomposition of 3D meshes, by Kyle Cesare, from <https://github.com/kylc/miniacd> (0.1.5), under
MIT OR Apache-2.0. An implementation of "Approximate Convex Decomposition for 3D Meshes with Collision-Aware Concavity
and Tree Search" (Wei et al., 2022).

Changes made for omni:

- the Python module, the command line, the file reader, the progress bar and the global allocator are removed;
- a cut gives one part per connected piece, and the walls of closed cavities are dropped: the legs of a table are four
  parts as soon as the top is cut off, where the original kept looking for planes between them;
- the search minimises the volume that the hulls add to the object, instead of the concavity of the worst part, which no
  single cut of such a shape lowers;
- at most 8 successive cuts, so that a shape that cannot meet the threshold still ends;
- vertices of a cut are merged by grid cell, not by a hash of it that overflowed.

What omni needs around it (closing open meshes, merging the parts down to a given number) is in
`crates/omni/src/targets/source/convex.rs`.
