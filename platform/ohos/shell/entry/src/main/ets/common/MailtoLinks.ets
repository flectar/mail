// Mailto links the system hands the app, kept until the native module can
// take them.

import { hilog } from '@kit.PerformanceAnalysisKit';

const LOG_TAG = 'FlectarOhos';
// The AppStorage key of the links waiting for the native module.
export const MAILTO_LINKS = 'flectarMailtoLinks';
// As many as the composer keeps waiting (MAX_PENDING_LINKS in
// src/mailto_links.rs), so a flood of launches can't grow the queue.
const MAX_WAITING_LINKS = 16;

// Keep `uri` until the native module can take it.
export function keepMailtoLink(uri: string): void {
  const waiting = AppStorage.get<string[]>(MAILTO_LINKS) ?? [];
  if (waiting.length >= MAX_WAITING_LINKS) {
    hilog.warn(0x0000, LOG_TAG, 'mailto link dropped, %{public}d already waiting',
      waiting.length);
    return;
  }
  AppStorage.setOrCreate(MAILTO_LINKS, waiting.concat([uri]));
}
