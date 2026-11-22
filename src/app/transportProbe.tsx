// Dev-only end-to-end transport harness. Disabled unless the build sets
// VITE_LUNO_TRANSPORT_PROBE=1. It opens All Music, optionally enables shuffle,
// then clicks 15 random rows and the real Next button, measuring click ->
// track_started, click -> first position, click -> player-title update, and
// frame gaps. This exercises the exact UI path a user takes.
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type { Bridge } from "./bridge";
import { projectionRenderStats } from "../state/backend_projection";
import type { EventEnvelope, TrackId } from "../shared/contracts";

interface Round {
  phase: string;
  round: number;
  invoke_ms?: number | null;
  snapshot_ms: number | null;
  started_ms: number | null;
  audio_ms: number | null;
  dom_ms: number | null;
  invoke_end_ms?: number | null;
  audible_ms?: number | null;
  title?: string;
  error?: string;
}

const ROUNDS = 15;

export function TransportProbe({ bridge }: { bridge: Bridge }) {
  const [status, setStatus] = useState("starting");

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    let roundFrom = 0;
    let lastStarted: { at: number; id: string } | null = null;
    const snapshots: Array<{ at: number; position: number; audible: string | null }> = [];
    const invokeBox: { value: { start: number; end?: number } | null } = { value: null };
    const originalNext = bridge.next.bind(bridge);
    const originalPlay = bridge.playWithContext.bind(bridge);
    (bridge as unknown as { next: () => Promise<unknown> }).next = async () => {
      const start = performance.now();
      invokeBox.value = { start };
      try { return await originalNext(); } finally { const current = invokeBox.value; if (current) current.end = performance.now(); }
    };
    (bridge as unknown as { playWithContext: (id: TrackId, context: TrackId[]) => Promise<unknown> }).playWithContext = async (id: TrackId, context: TrackId[]) => {
      const start = performance.now();
      invokeBox.value = { start };
      try { return await originalPlay(id, context); } finally { const current = invokeBox.value; if (current) current.end = performance.now(); }
    };
    const playerTitle = () => document.querySelector(".luno-player-copy strong")?.textContent ?? "";
    let frameMax = 0;
    let frameGaps = 0;
    let lastFrame = 0;
    let timerLagMax = 0;
    let lastTick = performance.now();
    const tickTimer = window.setInterval(() => {
      const now = performance.now();
      const lag = now - lastTick - 20;
      if (lag > timerLagMax) timerLagMax = lag;
      lastTick = now;
    }, 20);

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
    const tick = (time: number) => {
      if (lastFrame > 0) {
        const gap = time - lastFrame;
        if (gap > 120) { frameMax = Math.max(frameMax, gap); frameGaps += 1; }
      }
      lastFrame = time;
      if (!cancelled) requestAnimationFrame(tick);
    };

    void (async () => {
      try {
        getCurrentWindow().setFocus().catch(() => undefined);
        unlisten = await bridge.subscribe((event: EventEnvelope) => {
          if (event.event.type === "track_started") {
            lastStarted = { at: roundFrom > 0 ? performance.now() - roundFrom : 0, id: event.event.payload.track_id };
          }
          if (event.event.type === "playback_snapshot") {
            const snapshot = event.event.payload.snapshot;
            snapshots.push({ at: roundFrom > 0 ? performance.now() - roundFrom : 0, position: snapshot.position_ms, audible: snapshot.audible_track_id ?? null });
          }
        });
        await bridge.setVolume(0);
        await bridge.setVideoSurface(false);
        requestAnimationFrame(tick);

        let tracks: Array<{ id: string; title: string }> = [];
        const libraryDeadline = performance.now() + 240000;
        while (tracks.length === 0 && performance.now() < libraryDeadline && !cancelled) {
          const library = await bridge.getLibrary();
          tracks = (library as { tracks?: Array<{ id: string; title: string }> }).tracks ?? [];
          if (tracks.length === 0) await sleep(500);
        }
        if (tracks.length === 0) throw new Error("library snapshot has no tracks");
        let stable = tracks.length;
        let stableSince = performance.now();
        while (!cancelled && performance.now() - stableSince < 3000) {
          await sleep(200);
          const library = await bridge.getLibrary();
          const count = (library as { tracks?: unknown[] }).tracks?.length ?? 0;
          if (count !== stable) { stable = count; stableSince = performance.now(); }
        }
        const titleById = new Map(tracks.map((track) => [track.id, track.title]));
        setStatus(`library ${tracks.length}`);

        // Open All Music through the sidebar, exactly like a user.
        const visible = (element: Element) => !!(element as HTMLElement).offsetParent || (element as HTMLElement).getClientRects().length > 0;
        const allMusic = Array.from(document.querySelectorAll<HTMLElement>("button")).find((button) => visible(button) && (button.textContent ?? "").includes("All Music"));
        if (!allMusic) throw new Error("All Music sidebar entry not found");
        allMusic.click();
        await waitFor(() => document.querySelectorAll(".luno-track-row").length > 0, 10000);
        const shuffle = document.querySelector<HTMLButtonElement>('button[aria-label="Enable shuffle"]');
        if (shuffle && visible(shuffle)) { shuffle.click(); await sleep(150); }
        setStatus("All Music ready");

        const runUiRound = async (phase: string, round: number, click: () => string | null): Promise<Round> => {
          const startedBefore = lastStarted;
          const snapshotsBefore = snapshots.length;
          const titleBefore = playerTitle();
          const audibleBefore = snapshots.length > 0 ? snapshots[snapshots.length - 1].audible : null;
          invokeBox.value = null;
          roundFrom = performance.now();
          let error: string | undefined;
          let title: string | null = null;
          try {
            title = click();
          } catch (caught) {
            error = String(caught);
          }
          const sample: Round = { phase, round, snapshot_ms: null, started_ms: null, audio_ms: null, dom_ms: null, invoke_end_ms: null, audible_ms: null, title: title ?? undefined, error };
          if (!error) {
            const deadline = performance.now() + 15000;
            while (performance.now() < deadline && !cancelled) {
              const pending = invokeBox.value as { start: number; end?: number } | null;
              if (pending?.end) sample.invoke_end_ms = pending.end - roundFrom;
              if (sample.snapshot_ms === null && snapshots.length > snapshotsBefore) sample.snapshot_ms = snapshots[snapshotsBefore].at;
              if (sample.audible_ms === null) {
                const changed = snapshots.slice(snapshotsBefore).find((entry) => entry.audible !== null && entry.audible !== audibleBefore);
                if (changed) sample.audible_ms = changed.at;
              }
              if (sample.audio_ms === null) {
                const changed = snapshots.slice(snapshotsBefore).find((entry) => entry.audible !== null && entry.audible !== audibleBefore && entry.position > 0);
                if (changed) sample.audio_ms = changed.at;
              }
              if (sample.dom_ms === null) {
                const shown = playerTitle();
                if (shown && shown !== titleBefore) sample.dom_ms = performance.now() - roundFrom;
              }
              if (sample.dom_ms !== null && sample.invoke_end_ms !== null && sample.audio_ms !== null && sample.snapshot_ms !== null) break;
              await sleep(5);
            }
            if (lastStarted && lastStarted !== startedBefore) sample.started_ms = lastStarted.at;
            await sleep(250);
          }
          setStatus(`${phase} ${round}: inv ${sample.invoke_end_ms?.toFixed(0) ?? "?"} title ${sample.dom_ms?.toFixed(0) ?? "?"} start ${sample.started_ms?.toFixed(0) ?? "?"}`);
          return sample;
        };

        const samples: Round[] = [];
        for (let round = 1; round <= ROUNDS && !cancelled; round += 1) {
          samples.push(await runUiRound("ui-random", round, () => {
            const rows = Array.from(document.querySelectorAll<HTMLElement>(".luno-track-row")).filter(visible);
            if (rows.length === 0) throw new Error("no visible track rows");
            const row = rows[Math.floor(Math.random() * Math.min(rows.length, 24))];
            const title = row.querySelector(".luno-track-copy strong")?.textContent ?? null;
            row.click();
            return title;
          }));
        }
        for (let round = 1; round <= ROUNDS && !cancelled; round += 1) {
          samples.push(await runUiRound("ui-next", round, () => {
            const next = document.querySelector<HTMLButtonElement>('button[aria-label="Next track"]');
            if (!next) throw new Error("Next button not found");
            next.click();
            return null;
          }));
        }
        if (cancelled) return;
        await report({
          library: tracks.length,
          rows: document.querySelectorAll(".luno-track-row").length,
          shuffle: document.querySelector('button[aria-label="Disable shuffle"]') !== null,
          samples,
          frame_max_ms: frameMax,
          frame_gaps: frameGaps,
          timer_lag_max_ms: timerLagMax,
          render: projectionRenderStats(),
          started_events: lastStarted ? 1 : 0,
          snapshots: snapshots.length,
        });
        setStatus("reported");
      } catch (error) {
        if (cancelled) return;
        await report({ error: String(error) });
        setStatus("error: " + String(error));
      }
    })();

    return () => { cancelled = true; window.clearInterval(tickTimer); unlisten?.(); };
  }, [bridge]);

  return <div style={{ position: "fixed", bottom: 0, left: 0, zIndex: 9999, background: "#000", color: "#0f0", font: "11px monospace", padding: "4px 8px" }}>probe: {status}</div>;
}
