import { useState, type ReactNode } from "react";
import { ACCENT_COLORS, setAccentColor, useAccentColor } from "../state/appearance";

/** Destinations reachable from the settings rail. */
export type SettingsNavLink = "home" | "downloader" | "artwork" | "sync_review";

export interface SettingsViewProps {
  musicRoot?: string;
  libraryRootPath?: string;
  onLibraryRootSubmit?: (path: string) => void;
  autoDiscovery?: boolean;
  loading?: boolean;
  error?: string | null;
  onChooseMusicRoot?: () => void;
  onAutoDiscoveryChange?: (value: boolean) => void;
  transferManifest?: string;
  transferDestination?: string;
  onTransferManifestChange?: (value: string) => void;
  onTransferDestinationChange?: (value: string) => void;
  onTransferPreview?: () => void;
  onTransferApply?: () => void;
  onTransferExport?: () => void;
  transferResult?: string;
  /** Rail shortcuts into the app sections (only rendered when provided). */
  onNavigate?: (target: SettingsNavLink) => void;
  /** When set, the rail tab's screen renders in place of the settings panels. */
  screen?: ReactNode;
  activeScreen?: SettingsNavLink | null;
  /** Fired when the user picks a settings category (closes any open screen). */
  onScreenClosed?: () => void;
}

const CATEGORIES = ["Library", "Appearance", "Discovery", "Transfer"] as const;
type Category = (typeof CATEGORIES)[number];

const inputStyle = { width: "100%", padding: "11px 12px", color: "var(--luno-text)", background: "var(--luno-bg-3)", border: "1px solid var(--luno-border)", borderRadius: "var(--luno-radius)" };
const buttonStyle = { border: 0, borderRadius: "var(--luno-radius)", padding: "10px 14px", color: "var(--luno-bg)", background: "var(--luno-accent)", fontWeight: 700, cursor: "pointer" };
const buttonsDisabledStyle = (disabled: boolean) => ({ ...buttonStyle, opacity: disabled ? 0.5 : 1, cursor: disabled ? "not-allowed" : "pointer" });

/**
 * Dedicated two-pane settings page: a sticky category rail on the left and
 * the matching panel content on the right. The profile avatar in the top-left
 * of the shell navigates here.
 */
export function SettingsView({
  musicRoot = "Not configured", autoDiscovery = false,
  loading = false, error = null,
  libraryRootPath, onLibraryRootSubmit, onChooseMusicRoot, onAutoDiscoveryChange,
  transferManifest = "", transferDestination = "", transferResult = "", onTransferManifestChange, onTransferDestinationChange, onTransferPreview, onTransferApply, onTransferExport,
  onNavigate, screen = null, activeScreen = null, onScreenClosed,
}: SettingsViewProps) {
  const [category, setCategory] = useState<Category>("Library");
  const accent = useAccentColor();
  const [rootInput, setRootInput] = useState(libraryRootPath ?? "");
  const [rootError, setRootError] = useState<string | null>(null);
  const updateRoot = (value: string) => {
    setRootInput(value);
    setRootError(value.trim().length > 0 && !value.trim().startsWith("/") ? "Enter an absolute folder path." : null);
  };
  const section = (title: string, children: ReactNode) => <section aria-labelledby={`settings-${title}`} style={{ marginBottom: 34 }}>
    <h2 id={`settings-${title}`} style={{ fontSize: 16, margin: "0 0 14px", borderBottom: "1px solid var(--luno-border)", paddingBottom: 10 }}>{title}</h2>{children}
  </section>;
  const panels: Record<Category, ReactNode> = {
    Appearance: section("Appearance", <>
      <fieldset className="luno-accent-options">
        <legend>Accent colour</legend>
        <p>Choose the colour for buttons, highlights, and playback controls.</p>
        <div className="luno-accent-choices">
          {ACCENT_COLORS.map((option) => <label key={option.value} className="luno-accent-choice">
            <input type="radio" name="accent-colour" value={option.value} checked={accent === option.value} onChange={() => setAccentColor(option.value)} />
            <span className="luno-accent-swatch" style={{ background: option.color }} aria-hidden="true" />
            <span>{option.label}</span>
          </label>)}
        </div>
      </fieldset>
    </>),
    Library: section("Storage & Library", onLibraryRootSubmit ? <div><label htmlFor="music-root">Music folder</label><div style={{ display: "flex", gap: 10, marginTop: 8 }}><input id="music-root" autoCorrect="off" spellCheck={false} value={rootInput} onChange={(e) => updateRoot(e.target.value)} placeholder="/Users/you/Music" aria-describedby="music-root-error" style={{ ...inputStyle, flex: 1 }} /><button type="button" disabled={rootInput.trim().length === 0 || rootError !== null} onClick={() => onLibraryRootSubmit(rootInput)} style={buttonsDisabledStyle(rootInput.trim().length === 0 || rootError !== null)}>Set folder</button></div>{rootError && <p id="music-root-error" role="alert" style={{ color: "var(--luno-red)", margin: "6px 0" }}>{rootError}</p>}<p style={{ color: "var(--luno-text-2)" }}>Enter an absolute folder path; Luno scans it as your music library and downloads land inside it.</p></div> : <div><label htmlFor="music-root">Music folder</label><div style={{ display: "flex", gap: 10, marginTop: 8 }}><input id="music-root" autoCorrect="off" spellCheck={false} readOnly value={musicRoot} style={{ ...inputStyle, flex: 1 }} /><button type="button" onClick={onChooseMusicRoot} style={buttonStyle}>Change</button></div><p style={{ color: "var(--luno-text-2)" }}>Library scanning and downloads use this folder.</p></div>),
    Discovery: section("Discovery & Personalization", <>
      <div style={{ background: "var(--luno-bg)", padding: 18, borderRadius: 8, marginBottom: 18 }}><strong>Powered by ListenBrainz</strong><p style={{ color: "var(--luno-text-2)", lineHeight: 1.5, marginBottom: 0 }}>Recommendations come from ListenBrainz's public Labs data. No account, API key, or Luno server is required.</p></div>
      <label style={{ display: "flex", gap: 10, alignItems: "center", marginTop: 20 }}><input type="checkbox" checked={autoDiscovery} onChange={(e) => onAutoDiscoveryChange?.(e.target.checked)} /> Automatic recommendations</label>
    </>),
    Transfer: section("Library Transfer", <>
      <label htmlFor="transfer-manifest">Manifest JSON</label>
      <textarea id="transfer-manifest" autoCorrect="off" spellCheck={false} value={transferManifest} onChange={(e) => onTransferManifestChange?.(e.target.value)} rows={5} style={{ ...inputStyle, marginTop: 8, fontFamily: "monospace" }} />
      <label htmlFor="transfer-destination" style={{ display: "block", marginTop: 12 }}>Destination folder</label>
      <input id="transfer-destination" autoCorrect="off" spellCheck={false} value={transferDestination} onChange={(e) => onTransferDestinationChange?.(e.target.value)} style={{ ...inputStyle, marginTop: 8 }} />
        <div style={{ display: "flex", gap: 8, marginTop: 12 }}><button type="button" onClick={onTransferExport} style={buttonStyle}>Export current library</button><button type="button" onClick={onTransferPreview} style={buttonStyle}>Preview import</button><button type="button" onClick={onTransferApply} style={{ ...buttonStyle, background: "var(--luno-bg-3)", color: "var(--luno-text)" }}>Apply approved import</button></div>{transferResult && <p role="status" style={{ marginTop: 12 }}>{transferResult}</p>}
    </>),
  };
  return <div className="luno-settings">
    <nav className="luno-settings-nav" aria-label="Settings">
      <h1>Settings</h1>
      <button type="button" aria-current={activeScreen === "home" ? "true" : undefined} onClick={() => onNavigate?.("home")}>Home</button>
      <button type="button" aria-current={activeScreen === "downloader" ? "true" : undefined} onClick={() => onNavigate?.("downloader")}>Downloader</button>
      <button type="button" aria-current={activeScreen === "artwork" ? "true" : undefined} onClick={() => onNavigate?.("artwork")}>Artwork</button>
      <button type="button" aria-current={activeScreen === "sync_review" ? "true" : undefined} onClick={() => onNavigate?.("sync_review")}>Sync Review</button>
      {CATEGORIES.map((item) => <button key={item} type="button" aria-current={activeScreen == null && category === item ? "true" : undefined} onClick={() => { setCategory(item); onScreenClosed?.(); }}>{item}</button>)}
    </nav>
    <div className="luno-settings-content">
      {screen ? <div className="luno-settings-screen">{screen}</div>
        : <>
          <p style={{ color: "var(--luno-text-2)", margin: "0 0 18px" }}>Preferences and account connections</p>
          {loading && <p role="status" aria-live="polite" style={{ color: "var(--luno-text-2)" }}>Loading settings...</p>}
          {error && <p role="alert" style={{ color: "var(--luno-red)", background: "var(--luno-bg-3)", padding: 12, borderRadius: 6 }}>{error}</p>}
          {/* Every panel stays mounted (hidden) so deep links and tests see the
              full settings surface while only the active category is visible. */}
          {(Object.keys(panels) as Category[]).map((item) => <div key={item} hidden={item !== category}>{panels[item]}</div>)}
        </>}
    </div>
  </div>;
}
