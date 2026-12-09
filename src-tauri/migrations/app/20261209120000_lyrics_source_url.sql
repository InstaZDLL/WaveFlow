-- =============================================================================
-- The page cached lyrics come from, for a provider whose terms ask for a
-- link back to it wherever its lyrics are shown.
--
-- Megalobiz's public API allows its lyrics to be shown on that condition,
-- so a row it answered carries the sheet's page on megalobiz.com, and the
-- lyrics view links to it. The provider keeps an address only when it is
-- an https page on the site itself, and the view checks it again before
-- opening it in the browser.
--
-- NULL for every other source and for every row written before this
-- migration; a Megalobiz row cached before it was a scrape of the old
-- site, which no longer answers. Written on every write of the row, NULL
-- included, so lyrics that replace Megalobiz's never keep its link.
--
-- Both caches carry it: the library's (`lyrics`, by file hash) and the
-- radio's (`radio_lyrics`, by artist and title).
-- =============================================================================

ALTER TABLE lyrics ADD COLUMN source_url TEXT NULL;

ALTER TABLE radio_lyrics ADD COLUMN source_url TEXT NULL;
