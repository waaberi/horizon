// World files and media get separate budgets. Playing a long music track
// should never push the region files around the player out of memory.
const LIMIT = 16 * 1024 * 1024;

export function recentFiles(evict) {
  const sizes = new Map();
  let bytes = 0;
  function remove(file) {
    bytes -= sizes.get(file) ?? 0;
    sizes.delete(file);
  }
  function keep(file, size) {
    remove(file);
    // An oversized backup cannot stay in the cache even if we empty it.
    if (size > LIMIT) return evict(file);
    sizes.set(file, size);
    bytes += size;
    while (bytes > LIMIT) {
      const oldest = sizes.keys().next().value;
      remove(oldest);
      evict(oldest);
    }
  }
  return { keep, remove };
}
