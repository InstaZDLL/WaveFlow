import type { PlaylistFolder } from "./tauri/playlistFolders";

/**
 * The tree the folder rows describe, rebuilt wherever playlists are listed.
 *
 * The backend keeps the tree sound (no folder inside itself), but this
 * reads whatever it is given without trusting it: a playlist must never
 * vanish from the list because of a folder row. A folder whose parent is
 * missing, or that is part of a loop, stands at the top level, and a
 * playlist whose folder is unknown does too.
 */
export interface FolderNode<T> {
  folder: PlaylistFolder;
  /** 0 at the top level. */
  depth: number;
  folders: FolderNode<T>[];
  /** The playlists directly inside, in the order they were given. */
  items: T[];
  /** Playlists in the whole branch. */
  total: number;
}

export interface FolderTree<T> {
  folders: FolderNode<T>[];
  items: T[];
}

/** Names in the user's language, digits as numbers ("Mix 2" before
 *  "Mix 10"). A byte comparison files "Été" after "Zoo". */
export function nameCollator(language: string): Intl.Collator {
  return new Intl.Collator(language, { sensitivity: "base", numeric: true });
}

/** Each folder's parent, or `null` when it stands at the top level. */
function soundParents(folders: PlaylistFolder[]): Map<number, number | null> {
  const given = new Map(folders.map((f) => [f.id, f.parent_id]));
  const sound = new Map<number, number | null>();
  for (const { id, parent_id } of folders) {
    let parent = parent_id != null && given.has(parent_id) ? parent_id : null;
    // Climb: a chain that comes back to the folder is a loop, cut here. One
    // that loops higher up, without this folder, is cut at its own members.
    const seen = new Set<number>([id]);
    let above: number | null = parent;
    while (above != null && !seen.has(above)) {
      seen.add(above);
      above = given.get(above) ?? null;
    }
    if (above === id) parent = null;
    sound.set(id, parent);
  }
  return sound;
}

export function buildFolderTree<T>(
  folders: PlaylistFolder[],
  items: T[],
  folderIdOf: (item: T) => number | null,
  collator: Intl.Collator,
): FolderTree<T> {
  const parents = soundParents(folders);
  const nodes = new Map<number, FolderNode<T>>(
    folders.map((folder) => [
      folder.id,
      { folder, depth: 0, folders: [], items: [], total: 0 },
    ]),
  );
  const tree: FolderTree<T> = { folders: [], items: [] };
  for (const [id, node] of nodes) {
    const parent = parents.get(id) ?? null;
    (parent == null ? tree : nodes.get(parent)!).folders.push(node);
  }
  for (const item of items) {
    const id = folderIdOf(item);
    ((id != null ? nodes.get(id) : undefined) ?? tree).items.push(item);
  }
  const settle = (list: FolderNode<T>[], depth: number): number => {
    list.sort(
      (a, b) =>
        collator.compare(a.folder.name, b.folder.name) ||
        a.folder.id - b.folder.id,
    );
    let total = 0;
    for (const node of list) {
      node.depth = depth;
      node.total = node.items.length + settle(node.folders, depth + 1);
      total += node.total;
    }
    return total;
  };
  settle(tree.folders, 0);
  return tree;
}

/** The folders from the top level down to `id`, itself included. Empty for
 *  `null` or a folder that is not there. */
export function folderPath(
  folders: PlaylistFolder[],
  id: number | null,
): PlaylistFolder[] {
  const parents = soundParents(folders);
  const byId = new Map(folders.map((f) => [f.id, f]));
  const path: PlaylistFolder[] = [];
  let at = id;
  while (at != null) {
    const folder = byId.get(at);
    if (!folder || path.includes(folder)) break;
    path.unshift(folder);
    at = parents.get(at) ?? null;
  }
  return path;
}

/** The folder `id` stands in, `null` at the top level. */
export function parentFolder(
  folders: PlaylistFolder[],
  id: number,
): PlaylistFolder | null {
  const path = folderPath(folders, id);
  return path[path.length - 2] ?? null;
}

/** `id` and every folder under it: where it cannot be moved. */
export function folderBranch(
  folders: PlaylistFolder[],
  id: number,
): Set<number> {
  return new Set(
    folders
      .filter((f) => folderPath(folders, f.id).some((above) => above.id === id))
      .map((f) => f.id),
  );
}
