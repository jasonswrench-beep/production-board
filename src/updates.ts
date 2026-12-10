// The Update button: shown in the header when a newer version of the desktop
// app has been published. The web board has nothing to install, so it never
// shows it.

import { $, call, errText } from "./shared";

interface Available { version: string; current: string; notes: string }

const EVERY = 6 * 60 * 60 * 1000;
let busy = false;

async function check() {
  if (busy) return;
  const b = $<HTMLButtonElement>("update");
  let found: Available | null = null;
  // No release with update files yet, offline, and so on: just no button.
  try { found = await call<Available | null>("check_update"); } catch { return; }
  if (busy) return;
  b.hidden = !found;
  if (!found) return;
  b.textContent = "Update to " + found.version;
  b.title = "You have " + found.current + ". Installing " + found.version + " restarts Board; your board isn't touched.";
  b.disabled = false;
}

async function install() {
  const b = $<HTMLButtonElement>("update");
  const label = b.textContent;
  busy = true; b.disabled = true; b.textContent = "Updating…";
  try {
    await call("install_update"); // Board restarts on success.
  } catch (e) {
    busy = false; b.disabled = false; b.textContent = label;
    $("update-msg").textContent = errText(e) + " Your current version keeps working; try again later.";
    $("update-msg").hidden = false;
  }
}

export function setupUpdates() {
  $("update").addEventListener("click", () => { $("update-msg").hidden = true; void install(); });
  void check();
  window.setInterval(() => void check(), EVERY);
}
