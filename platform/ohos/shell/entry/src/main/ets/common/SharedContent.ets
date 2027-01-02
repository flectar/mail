// Text and file URIs another app shared to Flectar Mail, kept until the page
// and its native module can stage and open them.

import { hilog } from '@kit.PerformanceAnalysisKit';

const LOG_TAG = 'FlectarOhos';
// The AppStorage key of the shared payloads waiting for the native module.
export const SHARED_CONTENTS = 'flectarSharedContents';
// As many waiting shares as mailto links, so a flood of launches can't grow
// the queue without bound.
const MAX_WAITING_SHARES = 8;

export interface SharedContent {
  subject: string;
  text: string;
  uris: string[];
}

// Keep the JSON of one shared payload until the native module can take it.
export function keepSharedContent(json: string): void {
  const waiting = AppStorage.get<string[]>(SHARED_CONTENTS) ?? [];
  if (waiting.length >= MAX_WAITING_SHARES) {
    hilog.warn(0x0000, LOG_TAG, 'shared content dropped, %{public}d already waiting',
      waiting.length);
    return;
  }
  AppStorage.setOrCreate(SHARED_CONTENTS, waiting.concat([json]));
}

// Take one queued payload out before handing it to the page, so a later
// XComponent load doesn't replay it. Returns whether it was waiting.
export function takeSharedContent(json: string): boolean {
  const waiting = AppStorage.get<string[]>(SHARED_CONTENTS) ?? [];
  const index = waiting.indexOf(json);
  if (index < 0) {
    return false;
  }
  const next = waiting.slice();
  next.splice(index, 1);
  AppStorage.setOrCreate(SHARED_CONTENTS, next);
  return true;
}
