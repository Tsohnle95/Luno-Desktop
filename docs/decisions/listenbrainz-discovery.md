# Discovery Uses the Public ListenBrainz Labs Dataset

Status: accepted (desktop provider swap)

## Context

Last.fm recommendation calls stopped working under the new API access rules,
and requiring a paid Last.fm key, a listener account, or a Luno server was not
acceptable. Artist top tracks, tag search, and artist radio are not
track-to-track discovery substitutes. Luno Mobile already used ListenBrainz
Labs successfully, including real-library recommendations from ordinary
library titles that carry YouTube upload labels.

## Chosen Approach

- `DiscoveryService` resolves an artist/title seed through the unversioned Labs
  `acr-lookup` dataset and requests neighbors from `similar-recordings` with a
  pinned algorithm string.
- No credential is stored or sent. The only request identity is a descriptive
  `User-Agent`.
- A unique normalized recording match is required before asking for
  neighbors. Upload labels (“Official Music Video”, “Official Audio”, lyric
  variants) are stripped; version text such as “(Live)” is preserved.
- Neighbor rows must reference the resolved seed recording; the seed row itself
  is skipped. Empty results are valid success and are cached briefly. Labs'
  unbounded affinity score is normalized against the strongest neighbor so the
  existing 0..1 `match_score` contract keeps working.
- Cover Art Archive artwork carried by the similarity row is preserved; missing
  covers keep using the existing bounded Deezer lookup.
- Positive results cache for seven days and empty results for 30 minutes.
  Positive results remain usable as stale fallback for up to 30 days when the
  provider fails or rate limits. Requests are paced at one per second, and
  advertised rate-limit headers set a cooldown.
- The preview pipeline and durable save path are unchanged: previews remain
  temporary disposable transcodes, and an explicit save still queues the
  normal durable download.

## Consequences

- The Last.fm key settings surface, key-file read, and Tauri key commands are
  gone. Legacy migration readers and the historical Keychain item remain for
  user-data compatibility only.
- Labs is unversioned and its result quality varies by recording, including
  legitimate one-neighbor and zero-neighbor results. A provider failure is
  reported distinctly from an empty result.
- Hosted-use expectations are not guaranteed by open listening data. Confirm
  limits and attribution with MetaBrainz before broad release; a separately
  labeled fallback provider is out of scope until real-library testing shows a
  need.

## Evidence

- Rust unit tests pin seed resolution, upload-label handling, empty/malformed
  results, local filtering, cover art, caching, and rate-limit fallback.
- Mobile's implementation and tests (`ListenBrainzService`,
  `DiscoveryRepository`) were the behavioral reference.
