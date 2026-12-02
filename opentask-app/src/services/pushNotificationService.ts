import { apiFetch, isTauriEnvironment } from "./apiClient";
import type { Alert } from "../models";

export const DESKTOP_PUSH_ENABLED_KEY = "opentask.desktop-notifications-enabled";
const DESKTOP_SEEN_ALERTS_KEY = "opentask.desktop-seen-alert-ids";
const MAX_PERSISTED_SEEN_IDS = 300;
const MAX_ALERT_AGE_MS = 5 * 60 * 1000;

function urlBase64ToUint8Array(base64String: string): Uint8Array {
  const padding = "=".repeat((4 - (base64String.length % 4)) % 4);
  const base64 = (base64String + padding)
    .replace(/-/g, "+")
    .replace(/_/g, "/");

  const rawData = window.atob(base64);
  const outputArray = new Uint8Array(rawData.length);

  for (let i = 0; i < rawData.length; ++i) {
    outputArray[i] = rawData.charCodeAt(i);
  }
  return outputArray;
}

export const pushNotificationService = {
  dispatchedAlertIds: new Set<string>(),
  hasInitializedAlerts: false,
  hasHydratedSeenIds: false,
  sessionStartedAt: Date.now(),

  hydrateSeenAlertIds(): void {
    if (this.hasHydratedSeenIds || typeof window === "undefined") return;
    this.hasHydratedSeenIds = true;
    try {
      const raw = localStorage.getItem(DESKTOP_SEEN_ALERTS_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        for (const id of parsed) {
          if (id != null) this.dispatchedAlertIds.add(String(id));
        }
      }
    } catch {
      // Ignore corrupt localStorage entries
    }
  },

  persistSeenAlertIds(): void {
    if (typeof window === "undefined") return;
    try {
      const recentIds = Array.from(this.dispatchedAlertIds).slice(-MAX_PERSISTED_SEEN_IDS);
      if (this.dispatchedAlertIds.size > MAX_PERSISTED_SEEN_IDS) {
        this.dispatchedAlertIds = new Set(recentIds);
      }
      localStorage.setItem(DESKTOP_SEEN_ALERTS_KEY, JSON.stringify(recentIds));
    } catch {
      // Ignore storage quota errors
    }
  },

  isDesktop(): boolean {
    return isTauriEnvironment();
  },

  isSupported(): boolean {
    if (this.isDesktop()) return true;
    return (
      typeof window !== "undefined" &&
      "serviceWorker" in navigator &&
      "PushManager" in window &&
      "Notification" in window
    );
  },

  isDesktopEnabled(): boolean {
    if (typeof window === "undefined") return false;
    return localStorage.getItem(DESKTOP_PUSH_ENABLED_KEY) === "true";
  },

  async getPermissionState(): Promise<NotificationPermission> {
    if (typeof window === "undefined") return "denied";

    if (this.isDesktop()) {
      // In WebView2 on desktop, window.Notification.permission is 'granted' by default.
      // We enforce explicit user activation in OpenTask:
      if (!this.isDesktopEnabled()) {
        return "default"; // Standby until user explicitly enables it
      }

      try {
        const { isPermissionGranted } = await import("@tauri-apps/plugin-notification");
        const granted = await isPermissionGranted();
        return granted ? "granted" : "denied";
      } catch (err) {
        console.warn("[Desktop Notification] Failed to check permission:", err);
        return "default";
      }
    }

    if (!("Notification" in window)) {
      return "denied";
    }
    return Notification.permission;
  },

  async registerServiceWorker(): Promise<ServiceWorkerRegistration | null> {
    if (this.isDesktop() || !this.isSupported()) return null;
    try {
      const reg = await navigator.serviceWorker.register("/sw.js", { scope: "/" });
      await navigator.serviceWorker.ready;
      return reg;
    } catch (err) {
      console.error("[Push] Service Worker registration failed:", err);
      return null;
    }
  },

  async getVapidPublicKey(): Promise<string> {
    const data = await apiFetch<{ publicKey: string }>("/notifications/vapid-public-key");
    return data.publicKey;
  },

  async subscribe(userId?: string | number): Promise<boolean> {
    if (this.isDesktop()) {
      try {
        const { isPermissionGranted, requestPermission, sendNotification } = await import("@tauri-apps/plugin-notification");
        let granted = await isPermissionGranted();
        if (!granted) {
          const res = await requestPermission();
          granted = res === "granted";
        }

        if (!granted) {
          throw new Error("Desktop notification permission was denied by your operating system.");
        }

        localStorage.setItem(DESKTOP_PUSH_ENABLED_KEY, "true");

        // Send confirmation toast to verify system integration
        sendNotification({
          title: "🔔 OpenTask Desktop",
          body: "Desktop notifications have been activated successfully!",
        });

        return true;
      } catch (err: any) {
        console.error("[Desktop Notification] Failed to enable:", err);
        throw err;
      }
    }

    if (!this.isSupported()) {
      throw new Error("Push notifications are not supported in this browser.");
    }

    const permission = await Notification.requestPermission();
    if (permission !== "granted") {
      throw new Error("Push notification permission was not granted.");
    }

    const registration = await this.registerServiceWorker();
    if (!registration) {
      throw new Error("Service Worker could not be registered.");
    }

    let subscription = await registration.pushManager.getSubscription();

    if (!subscription) {
      const publicKey = await this.getVapidPublicKey();
      const applicationServerKey = urlBase64ToUint8Array(publicKey) as unknown as BufferSource;

      subscription = await registration.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey,
      });
    }

    const rawSub = subscription.toJSON();
    if (!rawSub.endpoint || !rawSub.keys?.p256dh || !rawSub.keys?.auth) {
      throw new Error("Incomplete push subscription generated by browser.");
    }

    await apiFetch("/notifications/subscribe", {
      method: "POST",
      body: JSON.stringify({
        endpoint: rawSub.endpoint,
        keys: {
          p256dh: rawSub.keys.p256dh,
          auth: rawSub.keys.auth,
        },
        user_id: userId,
      }),
    });

    return true;
  },

  async unsubscribe(): Promise<boolean> {
    if (this.isDesktop()) {
      localStorage.setItem(DESKTOP_PUSH_ENABLED_KEY, "false");
      return true;
    }

    try {
      if (!this.isSupported()) return true;
      const reg = await navigator.serviceWorker.getRegistration("/sw.js");
      if (reg) {
        const sub = await reg.pushManager.getSubscription();
        if (sub) {
          const endpoint = sub.endpoint;
          await sub.unsubscribe();
          try {
            await apiFetch("/notifications/unsubscribe", {
              method: "POST",
              body: JSON.stringify({ endpoint }),
            });
          } catch {
            // Ignore backend cleanup failure
          }
        }
      }
      return true;
    } catch (err) {
      console.warn("[Push] Unsubscribe error:", err);
      return false;
    }
  },

  async sendDesktopAlert(title: string, body: string): Promise<void> {
    if (!this.isDesktop() || !this.isDesktopEnabled()) return;
    try {
      const { sendNotification } = await import("@tauri-apps/plugin-notification");
      sendNotification({ title, body });
    } catch (err) {
      console.warn("[Desktop Notification] Failed to send notification:", err);
    }
  },

  notifyNewAlerts(alerts: Alert[]): void {
    if (!this.isDesktop() || !this.isDesktopEnabled()) return;
    if (!alerts || !Array.isArray(alerts)) return;

    this.hydrateSeenAlertIds();

    // Seed existing alerts on app startup so we don't bombard the user with historical logs
    if (!this.hasInitializedAlerts) {
      for (const alert of alerts) {
        if (alert.id != null) {
          this.dispatchedAlertIds.add(String(alert.id));
        }
      }
      this.hasInitializedAlerts = true;
      this.persistSeenAlertIds();
      return;
    }

    const now = Date.now();
    let addedSeen = false;

    // Dispatch OS notification ONLY for genuinely new, unresolved alerts created in this session
    for (const alert of alerts) {
      if (alert.id == null) continue;
      const alertId = String(alert.id);
      const alreadySeen = this.dispatchedAlertIds.has(alertId);
      if (!alreadySeen) {
        this.dispatchedAlertIds.add(alertId);
        addedSeen = true;
      }

      if (alreadySeen || alert.is_resolved) continue;

      const createdMs = alert.created_at ? Date.parse(alert.created_at) : NaN;
      const isFresh =
        Number.isFinite(createdMs) &&
        createdMs >= this.sessionStartedAt - 30_000 &&
        now - createdMs <= MAX_ALERT_AGE_MS;

      if (isFresh) {
        void this.sendDesktopAlert(
          alert.title || "🔔 OpenTask Alert",
          alert.description || "You have a new project event alert."
        );
      }
    }

    if (addedSeen) {
      this.persistSeenAlertIds();
    }
  },

  async sendTestAlert(): Promise<{ status: string; message: string; delivered: number }> {
    if (this.isDesktop()) {
      const { sendNotification } = await import("@tauri-apps/plugin-notification");
      sendNotification({
        title: "🔔 OpenTask Desktop Verification",
        body: "Native desktop notifications are active and verified!",
      });

      // Also dispatch to backend so an alert record is created in database history
      try {
        await apiFetch("/notifications/test", {
          method: "POST",
          body: JSON.stringify({
            title: "🔔 OpenTask Desktop Verification",
            body: "Native desktop notifications are active and verified!",
            url: "/notifications",
          }),
        });
      } catch {
        // Ignore backend test alert failure
      }

      return {
        status: "ok",
        message: "Desktop notification dispatched to your operating system!",
        delivered: 1,
      };
    }

    return await apiFetch<{ status: string; message: string; delivered: number }>(
      "/notifications/test",
      {
        method: "POST",
        body: JSON.stringify({
          title: "🔔 OpenTask Push Verification",
          body: "Push notification alert pipeline is active and verified!",
          url: "/notifications",
        }),
      }
    );
  },
};
