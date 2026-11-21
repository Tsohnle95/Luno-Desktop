import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke as tauriInvoke, type InvokeArgs } from "@tauri-apps/api/core";
import {
  CONTRACT_VERSION,
  type Command,
  type CommandEnvelope,
  type EventEnvelope,
  isCommandEnvelope,
  isEventEnvelope,
  type ShutdownReason,
  type TrackId,
  type JobId, type PlaylistId, type SettingsInput,
  parseEventEnvelope,
  isSearchResults,
  isPlaylistDownloadPreview,
  isRecommendationList,
  isPreviewSnapshot,
  isDiscoverSnapshot,
  type PreviewSeed,
  type Recommendation,
  type PlaylistSyncIssue,
  type PlaylistSyncCandidate,
  type PlaylistSyncSelection,
  type PlaylistSyncReviewSummary,
  type ArtworkCandidate,
  type ArtworkSearchSource,
  type SafeDeleteResult,
  isPlaylistSyncIssues,
  isPlaylistSyncCandidates,
  isPlaylistSyncSelection,
  isPlaylistSyncReviewSummary,
  isPlaylistSyncSources,
  isSafeDeleteResult,
  isArtworkCandidates,
} from "../shared/contracts";
import type { LibrarySnapshot } from "../shared/contracts";

export type MigrationStatus =
  | { status: "not_run" }
  | { status: "skipped"; reason: string }
  | { status: "completed"; warnings: number; snapshot_created: boolean; removed_previews: number }
  | { status: "failed"; reason: string };

export const BACKEND_EVENT = "backend-event";
export const BACKEND_COMMAND = "backend_command";
export const GATE5_EVENT = "gate5-smoke-event";

export function backendCommandArgs(envelope: unknown): InvokeArgs {
  return { payload: envelope };
}

export function isValidLibraryResponse(value: unknown): value is LibrarySnapshot {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const snapshot = value as Record<string, unknown>;
  return isEventEnvelope({
    version: CONTRACT_VERSION,
    event_id: "event-1",
    generation: snapshot.generation,
    job_id: null,
    session_id: null,
    event: { type: "library_snapshot", payload: { snapshot: value } },
  });
}

export interface BridgeTransport {
  invoke<T>(command: string, payload: unknown): Promise<T>;
  listen<T>(event: string, handler: (payload: T) => void): Promise<UnlistenFn>;
}

export const tauriTransport: BridgeTransport = {
  invoke: <T>(command: string, payload: unknown) => command === BACKEND_COMMAND
    ? tauriInvoke<T>(command, backendCommandArgs(payload))
    : payload == null ? tauriInvoke<T>(command) : tauriInvoke<T>(command, payload as InvokeArgs),
  listen: <T>(event: string, handler: (payload: T) => void) => listen<T>(event, (message) => handler(message.payload)),
};

let requestSequence = 0;
type UnitCommand = "get_library" | "scan_library" | "pause" | "resume" | "video_play" | "video_pause" | "get_recent" | "clear_recent" | "next" | "previous" | "clear_queue" | "toggle_shuffle";

function envelope(command: Command | UnitCommand): CommandEnvelope {
  const request_id = `frontend-${Date.now()}-${requestSequence++}`;
  const wireCommand: Command = typeof command === "string" ? { type: command } : command;
  const result = { version: CONTRACT_VERSION, request_id, command: wireCommand };
  if (!isCommandEnvelope(result)) throw new Error("invalid command envelope");
  return result;
}

function validEvent(value: unknown): EventEnvelope {
  const result = typeof value === "string" ? parseEventEnvelope(value) : value;
  if (!isEventEnvelope(result)) throw new Error("invalid or unsupported event envelope");
  return result;
}

export function createBridge(transport: BridgeTransport = tauriTransport) {
  const send = <T>(command: Command | UnitCommand) => transport.invoke<T>(BACKEND_COMMAND, envelope(command));
  return {
    getLibrary: () => send("get_library"),
    scanLibrary: () => send("scan_library"),
    loadConfig: (home: string) => send({ type: "load_config", payload: { home } }),
    registerRoot: (root: string) => send({ type: "register_root", payload: { root } }),
    promoteAudioOutput: (temporary: string, destination: string) => send({ type: "promote_audio_output", payload: { temporary, destination } }),
     syncMarkers: (folder: string) => send({ type: "sync_markers", payload: { folder } }),
      previewDownloadPlaylist: async (url: string, destination: string) => { const value = await send<unknown>({ type: "preview_download_playlist", payload: { url, destination } }); if (!isPlaylistDownloadPreview(value)) throw new Error("invalid playlist download preview response"); return value; },
      searchDownloader: async (query: string, try_soundcloud = true, limit = 10) => { const value = await send<unknown>({ type: "search_downloader", payload: { query, try_soundcloud, limit } }); if (!isSearchResults(value)) throw new Error("invalid downloader search response"); return value; },
      discover: async (artist: string, title: string, limit = 5) => { const value = await send<unknown>({ type: "discover", payload: { artist, title, limit } }); if (!isRecommendationList(value)) throw new Error("invalid discovery response"); return value; },
      previewTap: async (seeds: PreviewSeed[], key: string) => { const value = await send<unknown>({ type: "preview_tap", payload: { seeds, key } }); if (!isPreviewSnapshot(value)) throw new Error("invalid preview session response"); return value; },
      previewPrefetch: async (seeds: PreviewSeed[]) => { const value = await send<unknown>({ type: "preview_prefetch", payload: { seeds } }); if (!isPreviewSnapshot(value)) throw new Error("invalid preview session response"); return value; },
      previewNext: async () => { const value = await send<unknown>({ type: "preview_next" }); if (!isPreviewSnapshot(value)) throw new Error("invalid preview session response"); return value; },
      previewPrevious: async () => { const value = await send<unknown>({ type: "preview_previous" }); if (!isPreviewSnapshot(value)) throw new Error("invalid preview session response"); return value; },
      previewCancel: async () => { const value = await send<unknown>({ type: "preview_cancel" }); if (!isPreviewSnapshot(value)) throw new Error("invalid preview session response"); return value; },
      discoverEnable: async (seeds: PreviewSeed[]) => { const value = await send<unknown>({ type: "discover_enable", payload: { seeds } }); if (!isDiscoverSnapshot(value)) throw new Error("invalid discover session response"); return value; },
      discoverDisable: async () => { const value = await send<unknown>({ type: "discover_disable" }); if (!isDiscoverSnapshot(value)) throw new Error("invalid discover session response"); return value; },
      discoverAdvance: async () => { const value = await send<unknown>({ type: "discover_advance" }); if (!isDiscoverSnapshot(value)) throw new Error("invalid discover session response"); return value; },
      discoverSelect: async (key: TrackId) => { const value = await send<unknown>({ type: "discover_select", payload: { key } }); if (!isDiscoverSnapshot(value)) throw new Error("invalid discover session response"); return value; },
      saveRecommendation: (key: TrackId, playlist_id: PlaylistId) => send({ type: "save", payload: { key, playlist_id } }),
      validateDirectUrl: (url: string, destination: string) => send({ type: "validate_direct_url", payload: { url, destination } }),
      previewCsv: (csv: string) => send({ type: "preview_csv", payload: { csv } }),
      queueUrls: (urls: string[]) => send({ type: "queue_urls", payload: { urls } }),
      selectLibraryRoot: (root: string) => send({ type: "select_library_root", payload: { root } }),
      createPlaylist: (name: string) => send({ type: "create_playlist", payload: { name } }),
      setPlaylistUrl: (playlist_id: PlaylistId, url: string | null) => send({ type: "set_playlist_url", payload: { playlist_id, url } }),
      setPlaylistUrls: (playlist_id: PlaylistId, urls: string[]) => send({ type: "set_playlist_urls", payload: { playlist_id, urls } }),
      syncPlaylist: (playlist_id: PlaylistId) => send({ type: "sync_playlist", payload: { playlist_id } }),
      playlistSyncSources: async (playlist_id: PlaylistId): Promise<string[]> => { const value = await send<unknown>({ type: "playlist_sync_sources", payload: { playlist_id } }); if (!isPlaylistSyncSources(value)) throw new Error("invalid playlist sync sources response"); return value.urls; },
      playlistSyncLog: (playlist_id: PlaylistId) => send<{ entries: { title: string; video_id: string | null; source_video_id?: string; at_ms: number; status: string; reason: string | null }[] }>({ type: "playlist_sync_log", payload: { playlist_id } }),
      playlistSyncReviewSummary: async (): Promise<PlaylistSyncReviewSummary[]> => { const value = await send<unknown>({ type: "playlist_sync_review_summary" }); if (!isPlaylistSyncReviewSummary(value)) throw new Error("invalid playlist sync review summary response"); return value.entries; },
      playlistSyncIssues: async (playlist_id: PlaylistId) => { const value = await send<unknown>({ type: "playlist_sync_issues", payload: { playlist_id } }); if (!isPlaylistSyncIssues(value)) throw new Error("invalid playlist sync issues response"); return value.entries as PlaylistSyncIssue[]; },
      playlistSyncCandidates: async (playlist_id: PlaylistId, video_id: string) => { const value = await send<unknown>({ type: "playlist_sync_candidates", payload: { playlist_id, video_id } }); if (!isPlaylistSyncCandidates(value)) throw new Error("invalid playlist sync candidates response"); return value as PlaylistSyncCandidate[]; },
      playlistSyncSelectSource: async (playlist_id: PlaylistId, video_id: string, source_video_id: string) => { const value = await send<unknown>({ type: "playlist_sync_select_source", payload: { playlist_id, video_id, source_video_id } }); if (!isPlaylistSyncSelection(value)) throw new Error("invalid playlist sync source response"); return value as PlaylistSyncSelection; },
      playlistSyncResolveIssue: (playlist_id: PlaylistId, video_id: string, replacement_track_id: TrackId | null) => send({ type: "playlist_sync_resolve_issue", payload: { playlist_id, video_id, replacement_track_id } }),
      deletePlaylist: async (playlist_id: PlaylistId, final_copy_review_id?: string): Promise<SafeDeleteResult> => { const value = await send<unknown>({ type: "delete_playlist", payload: final_copy_review_id ? { playlist_id, final_copy_review_id } : { playlist_id } }); if (!isSafeDeleteResult(value)) throw new Error("invalid delete playlist response"); return value; },
      addTracksToPlaylist: (track_ids: TrackId[], playlist_id: PlaylistId) => send({ type: "add_tracks_to_playlist", payload: { track_ids, playlist_id } }),
      deleteTracks: async (track_ids: TrackId[], final_copy_review_id?: string): Promise<SafeDeleteResult> => { const value = await send<unknown>({ type: "delete_tracks", payload: final_copy_review_id ? { track_ids, final_copy_review_id } : { track_ids } }); if (!isSafeDeleteResult(value)) throw new Error("invalid delete tracks response"); return value; },
      editTrackMetadata: (track_id: TrackId, artist: string, title: string) => send({ type: "edit_track_metadata", payload: { track_id, artist, title } }),
     startDownload: (job_id: JobId, destination: string, helper: string, source = "") => send({ type: "start_download", payload: { job_id, destination, helper, source } }),
     bundleHelper: () => send({ type: "bundle_helper_path" }),
     retryDownload: (job_id: JobId) => send({ type: "retry_download", payload: { job_id } }),
     loadSettings: (home: string) => send({ type: "load_settings", payload: { home } }),
     resolveRuntimeHome: () => send({ type: "resolve_runtime_home" }),
     saveSettings: (home: string, settings: SettingsInput) => send({ type: "save_settings", payload: { home, settings } }),
     transferPreview: (manifest: string, destination: string) => send({ type: "transfer_preview", payload: { manifest, destination } }),
     transferExport: () => send({ type: "transfer_export" }),
     transferApply: (manifest: string, destination: string, approvals: Record<string, string>) => send({ type: "transfer_apply", payload: { manifest, destination, approvals } }),
    toggleFavorite: (track_id: TrackId) => send({ type: "toggle_favorite", payload: { track_id } }),
    recordRecent: (track_id: TrackId) => send({ type: "record_recent", payload: { track_id } }),
    getRecent: () => send("get_recent"),
    clearRecent: () => send("clear_recent"),
    importLegacyPlayCounts: (track_plays: Record<string, number>) => send({ type: "import_legacy_play_counts", payload: { track_plays } }),
    play: (track_id: string) => send({ type: "play", payload: { track_id } }),
    playWithContext: (track_id: TrackId, context: TrackId[]) => send({ type: "play_with_context", payload: { track_id, context } }),
    playFromPlaylist: (track_id: TrackId, context: TrackId[], playlist_id: PlaylistId) => send({ type: "play_from_playlist", payload: { track_id, context, playlist_id } }),
    next: () => send("next"),
    previous: () => send("previous"),
    playNext: (track_ids: TrackId[]) => send({ type: "play_next", payload: { track_ids } }),
    addToQueue: (track_ids: TrackId[]) => send({ type: "add_to_queue", payload: { track_ids } }),
    removeFromQueue: (index: number) => send({ type: "remove_from_queue", payload: { index } }),
    reorderQueue: (from: number, to: number) => send({ type: "reorder_queue", payload: { from, to } }),
    clearQueue: () => send("clear_queue"),
    toggleShuffle: () => send("toggle_shuffle"),
    setRepeat: (repeat: "off" | "one" | "all") => send({ type: "set_repeat", payload: { repeat } }),
    pause: () => send("pause"),
    seek: (position_ms: number) => {
      if (!Number.isSafeInteger(position_ms) || position_ms < 0) return Promise.reject(new Error("position_ms must be a non-negative integer"));
      return send({ type: "seek", payload: { position_ms } });
    },
    setVolume: (volume: number) => {
      if (!Number.isFinite(volume) || volume < 0 || volume > 1) return Promise.reject(new Error("volume must be within [0, 1]"));
      return send({ type: "set_volume", payload: { volume } });
    },
    videoSource: (track_id: TrackId) => send({ type: "video_source", payload: { track_id } }),
    videoStage: (track_id: TrackId) => send({ type: "video_stage", payload: { track_id } }),
    setVideoMode: (enabled: boolean) => send({ type: "set_video_mode", payload: { enabled } }),
    videoPlay: () => send("video_play"),
    videoPause: () => send("video_pause"),
    videoSeek: (position_ms: number) => send({ type: "video_seek", payload: { position_ms } }),
    videoResize: (width: number, height: number) => send({ type: "video_resize", payload: { width, height } }),
    videoFullscreen: (fullscreen: boolean) => send({ type: "video_fullscreen", payload: { fullscreen } }),
    setVideoSurface: (visible: boolean) => send({ type: "set_video_surface", payload: { visible } }),
    resume: () => send("resume"),
    migrationStatus: async (): Promise<MigrationStatus> => {
      const value = await transport.invoke<unknown>("migration_status", null);
      return parseMigrationStatus(value);
    },
    trackArtwork: async (trackId: TrackId): Promise<string | null> => {
      const value = await transport.invoke<unknown>("track_artwork", { trackId });
      return typeof value === "string" && value.startsWith("data:") ? value : null;
    },
    missingArtworkTracks: async (trackIds: TrackId[]): Promise<TrackId[]> => {
      if (trackIds.length > 100_000 || trackIds.some((id) => typeof id !== "string" || id.trim().length === 0)) {
        throw new Error("invalid artwork scan selection");
      }
      const value = await transport.invoke<unknown>("missing_artwork_tracks", { trackIds });
      if (!Array.isArray(value) || !value.every((id) => typeof id === "string" && id.trim().length > 0)) {
        throw new Error("invalid missing artwork response");
      }
      return value as TrackId[];
    },
    searchArtworkCandidates: async (trackId: TrackId, source: ArtworkSearchSource): Promise<ArtworkCandidate[]> => {
      const value = await transport.invoke<unknown>("search_artwork_candidates", { trackId, source });
      if (!isArtworkCandidates(value)) throw new Error("invalid artwork matches response");
      return value;
    },
    searchYouTubeArtworkCandidates: async (trackId: TrackId, query: string): Promise<ArtworkCandidate[]> => {
      const value = await transport.invoke<unknown>("search_youtube_artwork_candidates", { trackId, query });
      if (!isArtworkCandidates(value)) throw new Error("invalid YouTube artwork search response");
      return value;
    },
    applyArtworkCandidate: async (trackId: TrackId, candidateId: string): Promise<void> => {
      await transport.invoke<void>("apply_artwork_candidate", { trackId, candidateId });
    },
    trackDuration: async (trackId: TrackId): Promise<number | null> => {
      const value = await transport.invoke<unknown>("track_duration", { trackId });
      return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
    },
    discoveryKeyStatus: async (): Promise<{ configured: boolean }> => {
      const value = await transport.invoke<unknown>("discovery_key_status", null);
      return typeof value === "object" && value !== null && typeof (value as { configured?: unknown }).configured === "boolean"
        ? (value as { configured: boolean })
        : { configured: false };
    },
    saveDiscoveryKey: async (key: string): Promise<{ configured: boolean }> => {
      const value = await transport.invoke<unknown>("save_discovery_key", { key });
      return typeof value === "object" && value !== null && typeof (value as { configured?: unknown }).configured === "boolean"
        ? (value as { configured: boolean })
        : { configured: false };
    },
    cancelJob: (job_id: string) => send({ type: "cancel_job", payload: { job_id } }),
     shutdown: (reason: ShutdownReason) => send({ type: "shutdown", payload: { reason } }),
     gate5Smoke: (root: string, preview_root: string, video_root: string) => transport.invoke<Gate5SmokeResult>("gate5_smoke", { root, preview_root, video_root }),
     subscribeGate5Smoke: (handler: (result: Gate5SmokeResult) => void) => transport.listen<Gate5SmokeResult>(GATE5_EVENT, handler),
   subscribe: (handler: (event: EventEnvelope) => void) =>
      transport.listen<unknown>(BACKEND_EVENT, (payload) => handler(validEvent(payload))),
  };
}

export interface Gate5SmokeResult {
  discovery_items: number;
  discovery_artwork: boolean;
  artwork_design: number;
  preview_ready: boolean;
  preview_hidden_before_save: boolean;
  saved_visible_after_scan: boolean;
  video_ready: boolean;
  unobserved: string[];
}

export function parseMigrationStatus(value: unknown): MigrationStatus {
  if (value === "not_run") return { status: "not_run" };
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid migration status");
  const entries = Object.entries(value as Record<string, unknown>);
  if (entries.length !== 1) throw new Error("invalid migration status");
  const [status, details] = entries[0];
  if (!details || typeof details !== "object" || Array.isArray(details) || !status) throw new Error("invalid migration status");
  const item = details as Record<string, unknown>;
  if ((status === "skipped" || status === "failed") && typeof item.reason === "string" && Object.keys(item).length === 1) return { status: status as "skipped" | "failed", reason: item.reason };
  if (status === "completed" && typeof item.warnings === "number" && Number.isSafeInteger(item.warnings) && item.warnings >= 0
    && typeof item.snapshot_created === "boolean" && typeof item.removed_previews === "number"
    && Number.isSafeInteger(item.removed_previews) && item.removed_previews >= 0 && Object.keys(item).length === 3) return { status: "completed", warnings: item.warnings, snapshot_created: item.snapshot_created, removed_previews: item.removed_previews };
  throw new Error("invalid migration status");
}

export const bridge = createBridge();
export type Bridge = ReturnType<typeof createBridge>;
