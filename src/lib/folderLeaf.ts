/** The last segment of a root's path: the name a card leads with, the
 *  full path staying underneath to tell two roots of one name apart. */
export function folderLeaf(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const cut = Math.max(trimmed.lastIndexOf("\\"), trimmed.lastIndexOf("/"));
  // A root such as "/" trims to nothing: the path itself is its name.
  return (cut >= 0 ? trimmed.slice(cut + 1) : trimmed) || trimmed || path;
}
