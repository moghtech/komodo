import ExecutionEnvironment from "@docusaurus/ExecutionEnvironment";

// The sites proxied under this domain share localStorage, and so share the
// "theme" key. A page restored from the back/forward cache missed any theme
// change made on another site in the meantime, because storage events are not
// delivered to cached pages. Replay the current value as a storage event so
// Docusaurus re-syncs through its own cross-tab listener, which updates both
// <html data-theme> and the toggle state. A missing key means system mode.
if (ExecutionEnvironment.canUseDOM) {
  window.addEventListener("pageshow", (e) => {
    if (!e.persisted) return;
    try {
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: "theme",
          newValue: localStorage.getItem("theme"),
          storageArea: localStorage,
        }),
      );
    } catch {
      // Storage can be unavailable (privacy settings); keep the current theme.
    }
  });
}
