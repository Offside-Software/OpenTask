import { isTauriEnvironment } from "../services/apiClient";

/**
 * Opens an external URL in the OS default browser when running inside Tauri,
 * or in a new browser tab when running on the web.
 */
export async function openExternalUrl(url?: string | null): Promise<void> {
  if (!url || typeof window === "undefined") return;
  const trimmed = url.trim();
  if (!trimmed) return;

  if (!/^(https?:\/\/|mailto:)/i.test(trimmed)) {
    return;
  }

  if (isTauriEnvironment()) {
    try {
      const { openUrl } = await import("@tauri-apps/plugin-opener");
      await openUrl(trimmed);
      return;
    } catch (err) {
      console.warn("[openExternalUrl] Tauri opener failed, falling back to window.open:", err);
    }
  }

  window.open(trimmed, "_blank", "noopener,noreferrer");
}
