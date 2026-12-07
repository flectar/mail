// Publishing notifications from both the visible page and the headless
// WorkScheduler extension. Rust sends the localized words and payloads as
// JSON; this lays the notification out and carries clicks and buttons back.

import { wantAgent } from '@kit.AbilityKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { notificationManager } from '@kit.NotificationKit';
import { hilog } from '@kit.PerformanceAnalysisKit';

const LOG_TAG = 'FlectarOhos';
const FALLBACK_TITLE = 'New mail';
const FALLBACK_TEXT = '(No subject)';

interface NotifyAction {
  title: string;
  payload: string;
}

interface NotifyRequest {
  id: number;
  key: string;
  title: string;
  body: string;
  preview: string;
  account: string;
  count: number;
  receivedAt: number;
  expiresAt: number;
  sound: boolean;
  reminder: boolean;
  group: string;
  open: string;
  actions: NotifyAction[];
}

// A stable request code for one button, so two buttons on the same
// notification get separate PendingIntents without leaving the 31-bit id
// range.
function requestCode(payload: string, index: number): number {
  let hash = 2166136261;
  for (let i = 0; i < payload.length; i++) {
    hash ^= payload.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return Math.abs((hash + index) % 2147483647);
}

export async function publishNotification(
  bundleName: string, abilityName: string, json: string): Promise<void> {
  try {
    const request = JSON.parse(json) as NotifyRequest;
    const title = request.title.trim().length > 0 ? request.title : FALLBACK_TITLE;
    const text = request.body.trim().length > 0 ? request.body : FALLBACK_TEXT;
    const id = request.id;
    const opening = await wantAgent.getWantAgent({
      wants: [{
        bundleName,
        abilityName,
        parameters: {
          flectar_payload: request.open,
          flectar_notification_id: id,
        },
      }],
      actionType: wantAgent.OperationType.START_ABILITY,
      requestCode: id,
    });
    const actionButtons: notificationManager.NotificationActionButton[] = [];
    for (let index = 0; index < request.actions.length && index < 3; index++) {
      const action = request.actions[index];
      const actionAgent = await wantAgent.getWantAgent({
        wants: [{
          bundleName,
          abilityName,
          parameters: {
            flectar_payload: action.payload,
            flectar_notification_id: id,
          },
        }],
        actionType: wantAgent.OperationType.START_ABILITY,
        requestCode: requestCode(action.payload, index),
      });
      actionButtons.push({ title: action.title, wantAgent: actionAgent });
    }
    const normal: notificationManager.NotificationBasicContent = { title, text };
    if (request.preview.length > 0) {
      normal.additionalText = request.preview;
    }
    // A reminder uses the service-information slot; a quiet notification the
    // content-information slot, which shows in the center without a banner or
    // sound.
    const slot = request.sound
      ? (request.reminder
        ? notificationManager.SlotType.SERVICE_INFORMATION
        : notificationManager.SlotType.SOCIAL_COMMUNICATION)
      : notificationManager.SlotType.CONTENT_INFORMATION;
    const notification: notificationManager.NotificationRequest = {
      id,
      notificationSlotType: slot,
      content: {
        notificationContentType:
          notificationManager.ContentType.NOTIFICATION_CONTENT_BASIC_TEXT,
        normal,
      },
      wantAgent: opening,
      groupName: request.group,
      tapDismissed: true,
    };
    if (actionButtons.length > 0) {
      notification.actionButtons = actionButtons;
    }
    if (request.expiresAt > Date.now()) {
      notification.autoDeletedTime = request.expiresAt;
    }
    await notificationManager.publish(notification);
    hilog.info(0x0000, LOG_TAG, 'notification published');
  } catch (error) {
    hilog.error(0x0000, LOG_TAG, 'notification failed: %{public}s',
      (error as BusinessError).message);
  }
}

export function withdrawNotifications(idsJson: string): void {
  try {
    const ids = JSON.parse(idsJson) as number[];
    for (const id of ids) {
      notificationManager.cancel(id).catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG, 'notification cancel failed: %{public}d %{public}s',
          error.code, error.message);
      });
    }
  } catch (error) {
    hilog.error(0x0000, LOG_TAG, 'notification withdraw failed: %{public}s',
      (error as BusinessError).message);
  }
}

export function setBadge(count: number): void {
  notificationManager.setBadgeNumber(count > 0 ? count : 0)
    .catch((error: BusinessError): void => {
      hilog.error(0x0000, LOG_TAG, 'notification badge failed: %{public}d %{public}s',
        error.code, error.message);
    });
}
