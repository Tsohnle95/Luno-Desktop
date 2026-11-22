// Dev-only end-to-end transport harness. Disabled unless the build sets
// VITE_LUNO_TRANSPORT_PROBE=1. Plays 15 random songs (row-click path) then 15
// next-tracks, measuring invoke latency, event arrival, and first position.
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type { Bridge } from "./bridge";
import type { EventEnvelope, TrackId } from "../shared/contracts";

interface Round {
  phase: "random" | "next";
  round: number;
  invoke_ms: number | null;
  snapshot_ms: number | null;
  started_ms: number | null;
  audio_ms: number | null;
  error?: string;
}

const RANDOM_ROUNDS = 15;
const NEXT_ROUNDS = 15;

export function TransportProbe({ bridge }: { bridge: Bridge }) {
  const [status, setStatus] = useState("starting");

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    let roundFrom = 0;
    const started: number[] = [];
    const snapshots: Array<{ at: number; position: number }> = [];

    const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    const report = async (payload: unknown) => {
      try { await invoke("probe_report", { payload: JSON.stringify(payload) }); } catch (error) { console.error("probe_report failed", error); }
    };
    const waitFor = async (predicate: () => boolean, timeoutMs: number) => {
      const deadline = performance.now() + timeoutMs;
      while (performance.now() < deadline && !cancelled) {
        if (predicate()) return true;
        await sleep(5);
      }
      return predicate();
    };

    void (async () => {
      try {
        getCurrentWindow().setFocus().catch(() => undefined);
        unlisten = await bridge.subscribe((event: EventEnvelope) => {
          const arrival = roundFrom > 0 ? performance.now() - roundFrom : 0;
          if (event.event.type === "track_started") started.push(arrival);
          if (event.event.type === "playback_snapshot") {
            snapshots.push({ at: arrival, position: event.event.payload.snapshot.position_ms });
          }
        });
        await bridge.setVolume(0);
        // The dev webview can restore the song-page route, which would start
        // video staging and pollute transport timings. The reported scenario is
        // browsing All Music, so keep the surface off for the whole run.
        await bridge.setVideoSurface(false);
        let ids: string[] = [];
        const libraryDeadline = performance.now() + 240000;
        while (ids.length === 0 && performance.now() < libraryDeadline && !cancelled) {
          const library = await bridge.getLibrary();
          ids = (library as { tracks?: Array<{ id: string }> }).tracks?.map((track) => track.id) ?? [];
          if (ids.length === 0) await sleep(500);
        }
        if (ids.length === 0) throw new Error("library snapshot has no tracks");
        // Let the startup scan settle: clicking during the initial library
        // rebuild measures scan contention, not steady-state transport.
        let stableCount = ids.length;
        let stableSince = performance.now();
        while (!cancelled && performance.now() - stableSince < 3000) {
          await sleep(200);
          const library = await bridge.getLibrary();
          const count = (library as { tracks?: Array<{ id: string }> }).tracks?.length ?? 0;
          if (count !== stableCount) { stableCount = count; stableSince = performance.now(); }
        }
        const settled = await bridge.getLibrary();
        ids = (settled as { tracks?: Array<{ id: string }> }).tracks?.map((track) => track.id) ?? ids;
        setStatus(`library ${ids.length}`);

        const samples: Round[] = [];
        const runRound = async (phase: "random" | "next", round: number): Promise<Round> => {
          await bridge.setVideoSurface(false);
          const startedBefore = started.length;
          const snapshotsBefore = snapshots.length;
          roundFrom = performance.now();
          const from = roundFrom;
          let invokeMs: number | null = null;
          let error: string | undefined;
          try {
            if (phase === "random") {
              const trackId = ids[Math.floor(Math.random() * ids.length)];
              await bridge.playWithContext(trackId, ids as TrackId[]);
            } else {
              await bridge.next();
            }
            invokeMs = performance.now() - from;
          } catch (caught) {
            error = String(caught);
          }
          let startedMs: number | null = null;
          let audioMs: number | null = null;
          let snapshotMs: number | null = null;
          if (!error) {
            await waitFor(() => {
              if (snapshotMs === null && snapshots.length > snapshotsBefore) snapshotMs = snapshots[snapshotsBefore].at;
              if (audioMs === null) {
                const hit = snapshots.slice(snapshotsBefore).find((entry) => entry.position > 0);
                if (hit) audioMs = hit.at;
              }
              return started.length > startedBefore;
            }, 15000);
            if (started.length > startedBefore) startedMs = started[startedBefore];
            // Let audio actually advance before the next random click.
            await sleep(250);
          }
          const sample: Round = { phase, round, invoke_ms: invokeMs, snapshot_ms: snapshotMs, started_ms: startedMs, audio_ms: audioMs, error };
          const fmt = (value: number | null) => (value === null ? "?" : value.toFixed(0));
          setStatus(`${phase} ${round}: invoke ${fmt(invokeMs)} started ${fmt(startedMs)} audio ${fmt(audioMs)}`);
          return sample;
        };

        for (let round = 1; round <= RANDOM_ROUNDS && !cancelled; round += 1) samples.push(await runRound("random", round));
        for (let round = 1; round <= NEXT_ROUNDS && !cancelled; round += 1) samples.push(await runRound("next", round));
        if (cancelled) return;
        await report({ library: ids.length, samples, started_events: started.length, snapshots: snapshots.length });
        setStatus("reported");
      } catch (error) {
        if (cancelled) return;
        await report({ error: String(error) });
        setStatus("error: " + String(error));
      }
    })();

    return () => { cancelled = true; unlisten?.(); };
  }, [bridge]);

  return <div style={{ position: "fixed", bottom: 0, left: 0, zIndex: 9999, background: "#000", color: "#0f0", font: "11px monospace", padding: "4px 8px" }}>probe: {status}</div>;
}
