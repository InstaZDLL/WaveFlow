-- Folders the playlists are filed in, nested, one tree per profile (#1263).
-- The tree is this device's own: a folder has no counterpart on a server,
-- and nothing about it is ever queued for one.
--
-- `ON DELETE SET NULL` on both references: whatever deletes a folder
-- without going through `playlist_folder::delete` (which moves the content
-- up to the folder's parent first), its content comes back to the top
-- level. No path through here deletes a playlist.
CREATE TABLE playlist_folder (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    parent_id    INTEGER REFERENCES playlist_folder(id) ON DELETE SET NULL,
    name         TEXT    NOT NULL,
    is_collapsed INTEGER NOT NULL DEFAULT 0 CHECK (is_collapsed IN (0, 1)),
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);

CREATE INDEX idx_playlist_folder_parent ON playlist_folder(parent_id);

-- NULL: at the top level, where every playlist is until it is filed.
ALTER TABLE playlist
    ADD COLUMN folder_id INTEGER REFERENCES playlist_folder(id) ON DELETE SET NULL;

CREATE INDEX idx_playlist_folder_id ON playlist(folder_id);

-- Where a playlist of the server is filed. A table of its own rather than
-- a column on `remote_playlist`, which a snapshot empties and writes anew;
-- for the same reason no foreign key ties it to that table, and the sync
-- drops the rows whose playlist the server no longer has.
CREATE TABLE remote_playlist_folder (
    remote_id TEXT    PRIMARY KEY,
    folder_id INTEGER NOT NULL REFERENCES playlist_folder(id) ON DELETE CASCADE
);

CREATE INDEX idx_remote_playlist_folder_folder ON remote_playlist_folder(folder_id);
