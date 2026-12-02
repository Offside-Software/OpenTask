import type { Alert, ExtractedTaskPayload } from "../models";
import { apiFetch } from "./apiClient";

export const alertService = {
  getMyAlerts: async (
    userId?: number | string,
    limit?: number,
    offset?: number
  ): Promise<Alert[]> => {
    const params = new URLSearchParams();
    if (userId) params.set("user_id", String(userId));
    if (limit !== undefined) params.set("limit", String(limit));
    if (offset !== undefined) params.set("offset", String(offset));
    const qs = params.toString();
    const url = qs ? `/alerts?${qs}` : "/alerts";
    return await apiFetch<Alert[]>(url);
  },

  /**
   * Data-contract compliant: fetches only unresolved alerts for a specific
   * user from GET /users/{userId}/alerts.
   * The response omits is_resolved (backend guarantees unresolved-only).
   */
  getAlertsForUser: async (userId: number | string): Promise<Alert[]> => {
    return await apiFetch<Alert[]>(`/users/${userId}/alerts`);
  },

  resolveAlert: async (id: number | string): Promise<void> => {
    await apiFetch(`/alerts/${id}`, {
      method: "PUT",
      body: JSON.stringify({ is_resolved: true }),
    });
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent("opentask:alerts-updated"));
      try {
        const channel = new BroadcastChannel("opentask:alerts-channel");
        channel.postMessage("updated");
        channel.close();
      } catch {
        // Ignore
      }
    }
  },

  resolveAlertsBatch: async (
    alertIds: (number | string)[],
    options?: { resolveAll?: boolean; userId?: number | string }
  ): Promise<{ status: string; updated: number }> => {
    const res = await apiFetch<{ status: string; updated: number }>(
      "/alerts/batch-resolve",
      {
        method: "PUT",
        body: JSON.stringify({
          alert_ids: alertIds.map((id) => String(id)),
          resolve_all: Boolean(options?.resolveAll),
          user_id: options?.userId != null ? String(options.userId) : undefined,
          is_resolved: true,
        }),
      }
    );
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent("opentask:alerts-updated"));
      try {
        const channel = new BroadcastChannel("opentask:alerts-channel");
        channel.postMessage("updated");
        channel.close();
      } catch {
        // Ignore
      }
    }
    return res;
  },

  confirmTasks: async (
    alertId: number | string,
    projectId: number | string,
    tasks: ExtractedTaskPayload[],
  ): Promise<{ status: string; tasks_created: number }> => {
    return await apiFetch("/api/v1/tasks/batch-review", {
      method: "POST",
      body: JSON.stringify({ alert_id: alertId, project_id: projectId, tasks }),
    });
  },
};
