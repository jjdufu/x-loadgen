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
let windowBlurred = false;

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
    hasFocus: !windowBlurred && document.hasFocus(),
  };
}

function handleWindowBlur(): void {
  windowBlurred = true;
  syncActivityState();
}

function handleWindowFocus(): void {
  windowBlurred = false;
  syncActivityState();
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

  if (typeof window !== "undefined" && typeof window.focus === "function") {
    const origWindowFocus = window.focus.bind(window);
    try {
      window.focus = function guardedWindowFocus(): void {
        if (!canProgrammaticallyFocus()) return;
        origWindowFocus();
      };
    } catch {
      // Ignore read-only window.focus environments
    }
  }

  if (
    typeof Element !== "undefined" &&
    typeof Element.prototype.scrollIntoView === "function"
  ) {
    const origScrollIntoView = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = function guardedScrollIntoView(
      arg?: boolean | ScrollIntoViewOptions,
    ): void {
      if (!canProgrammaticallyFocus()) return;
      origScrollIntoView.call(this, arg);
    };
  }

  if (
    typeof HTMLDialogElement !== "undefined" &&
    typeof HTMLDialogElement.prototype.showModal === "function"
  ) {
    const origShowModal = HTMLDialogElement.prototype.showModal;
    HTMLDialogElement.prototype.showModal = function guardedShowModal(): void {
      if (!canProgrammaticallyFocus()) return;
      origShowModal.call(this);
    };
  }
}

export function initActivityMonitor(): void {
  if (typeof window === "undefined") return;
  installBackgroundFocusGuard();
  if (listenersAttached) return;
  listenersAttached = true;
  windowBlurred = false;
  syncActivityState();
  document.addEventListener("visibilitychange", syncActivityState, {
    passive: true,
  });
  window.addEventListener("focus", handleWindowFocus, { passive: true });
  window.addEventListener("blur", handleWindowBlur, { passive: true });
  window.addEventListener("pageshow", handleWindowFocus, { passive: true });
  window.addEventListener("pagehide", handleWindowBlur, { passive: true });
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
