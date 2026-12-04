import { ref } from "vue";
import { shouldAllowProgrammaticFocus } from "./activityPolicy";

export const isPageVisible = ref<boolean>(
  typeof document === "undefined" ? true : document.visibilityState === "visible",
);

export const isWindowFocused = ref<boolean>(
  typeof document === "undefined" ? true : document.hasFocus(),
);

let listenersAttached = false;
let focusPatched = false;

function readDocumentState(): {
  documentHidden: boolean;
  visibilityState: string;
  hasFocus: boolean;
} {
  if (typeof document === "undefined") {
    return { documentHidden: false, visibilityState: "visible", hasFocus: true };
  }
  return {
    documentHidden: document.hidden,
    visibilityState: document.visibilityState,
    hasFocus: document.hasFocus(),
  };
}

function syncActivityState(): void {
  if (typeof document === "undefined") return;
  const snapshot = readDocumentState();
  isPageVisible.value =
    !snapshot.documentHidden && snapshot.visibilityState === "visible";
  isWindowFocused.value = isPageVisible.value && snapshot.hasFocus;
}

function installBackgroundFocusGuard(): void {
  if (focusPatched || typeof HTMLElement === "undefined") return;
  focusPatched = true;

  const origHtmlFocus = HTMLElement.prototype.focus;
  HTMLElement.prototype.focus = function guardedHtmlFocus(
    options?: FocusOptions,
  ): void {
    if (!canProgrammaticallyFocus()) return;
    origHtmlFocus.call(this, options);
  };

  if (
    typeof SVGElement !== "undefined" &&
    typeof SVGElement.prototype.focus === "function"
  ) {
    const origSvgFocus = SVGElement.prototype.focus;
    SVGElement.prototype.focus = function guardedSvgFocus(
      options?: FocusOptions,
    ): void {
      if (!canProgrammaticallyFocus()) return;
      origSvgFocus.call(this, options);
    };
  }
}

export function initActivityMonitor(): void {
  if (typeof window === "undefined") return;
  installBackgroundFocusGuard();
  if (listenersAttached) return;
  listenersAttached = true;
  syncActivityState();
  document.addEventListener("visibilitychange", syncActivityState, {
    passive: true,
  });
  window.addEventListener("focus", syncActivityState, { passive: true });
  window.addEventListener("blur", syncActivityState, { passive: true });
  window.addEventListener("pageshow", syncActivityState, { passive: true });
  window.addEventListener("pagehide", syncActivityState, { passive: true });
}

/**
 * Returns true only when this browser tab is both visible and holds OS/window
 * focus. Used before explicit `.focus()` calls (rename, clipboard fallback,
 * keyboard tab cycling) and before handling global shortcuts.
 */
export function canProgrammaticallyFocus(): boolean {
  if (typeof document === "undefined") return false;
  const snapshot = readDocumentState();
  return shouldAllowProgrammaticFocus({
    ...snapshot,
    blurredSinceGesture: false,
    gestureAgeMs: null,
    maxGestureAgeMs: null,
  });
}

/**
 * Handler for Reka UI `open-auto-focus` / `close-auto-focus`.
 *
 * Always cancels library auto-focus without scheduling a deferred `.focus()`,
 * preventing overlays from stealing focus from active inputs or background
 * windows across OS workspaces.
 */
export function guardAutoFocusEvent(event: Event): void {
  event.preventDefault();
}
