// views/notifications/index.ts — mount entry point for the tray view.

import { mountView, requestViewUpdate } from "../../state/reactive.js";
import { initNotificationsStore, onUnreadCountChange } from "../../state/notifications-store.js";
import {
  resetListState,
  refreshNotificationHead,
  renderView,
  hasUnread,
  markAllReadOnClose,
  markAsRead,
  subscribeNotificationEvents,
} from "./list.js";
import { closeOverlay, resetDndState, setDndOnMarkAsRead } from "./dnd-overlay.js";

import { subscribeLogsStatus } from "../../state/ws.js";
import { subscribeWs } from "../../state/ws-bus.js";
import { createVisibilityAwareInterval } from "../../lib/visibility-aware-interval.js";

export async function mountNotifications(
  target?: HTMLElement | null | string,
): Promise<(() => void) | void> {
  const container = (target instanceof HTMLElement) ? target : document.getElementById("main");
  if (!container || !container.isConnected) return;

  resetListState();
  resetDndState();

  setDndOnMarkAsRead((id) => { void markAsRead(id); });

  const cleanupReactive: () => void = mountView(container, renderView);

  const unsubEvents = subscribeNotificationEvents();
  const unsubCount = onUnreadCountChange(() => requestViewUpdate(container));
  initNotificationsStore();

  const refresh = () => container.isConnected ? refreshNotificationHead() : Promise.resolve();
  let wasConnected = false;
  const unsubStatus = subscribeLogsStatus((status) => {
    const connected = status === "connected";
    if (connected && !wasConnected) void refresh();
    wasConnected = connected;
  });
  const unsubLag = subscribeWs("lag_warning", (msg) => {
    if (msg.channel === "notifications") void refresh();
  });
  // Recover rows when WS delivery is unavailable, including on tab resume.
  const poll = createVisibilityAwareInterval(refresh, 15_000);
  void refresh();

  return () => {
    unsubEvents(); unsubCount(); unsubStatus(); unsubLag(); poll.stop();
    closeOverlay();
    cleanupReactive();
    if (hasUnread()) void markAllReadOnClose();
    resetListState();
  };
}
