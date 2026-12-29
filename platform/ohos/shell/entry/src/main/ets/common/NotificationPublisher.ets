// Publishing notifications from the page. Rust sends the localized words and
// payloads as JSON; this lays the notification out and carries clicks and
// buttons back.

import { common, wantAgent } from '@kit.AbilityKit';
import { BusinessError, deviceInfo } from '@kit.BasicServicesKit';
import { notificationManager } from '@kit.NotificationKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { preferences } from '@kit.ArkData';
import { util } from '@kit.ArkTS';

const LOG_TAG = 'FlectarOhos';
export const ACTION_TOKEN_STORE = 'flectar_notifications';
// The token in GSKV, under a name of its own: earlier builds keep it in an XML
// file named ACTION_TOKEN_STORE, and the system won't open a name as GSKV once
// its XML file exists.
const SHARED_ACTION_TOKEN_STORE = 'flectar_notification_token';
export const ACTION_TOKEN_KEY = 'action_token';
// NotificationFlagStatus.TYPE_CLOSE; the SDK does not export the enum here.
const NOTIFICATION_FLAG_CLOSE = 2;
let actionTokenLoad: Promise<string> | undefined = undefined;

interface NotifyAction {
  title: string;
  payload: string;
}

interface NotifyRequest {
  id: number;
  title: string;
  body: string;
  preview: string;
  expiresAt: number;
  sound: boolean;
  group: string;
  open: string;
  actions: NotifyAction[];
}

// A stable request code for one button, so two buttons on the same
// notification get separate WantAgents without leaving the 31-bit id range.
function requestCode(payload: string, index: number): number {
  let hash = 2166136261;
  for (let i = 0; i < payload.length; i++) {
    hash ^= payload.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return Math.abs((hash + index) % 2147483647);
}

// The secret a button's Want carries. Other apps can start the exported
// ability, but they cannot guess this token, so the ability lets a Want act
// only when the token matches the one stored for this install. Notifications
// published together share one read, so each carries the token that is
// stored.
export function actionToken(context: common.Context): Promise<string> {
  if (actionTokenLoad !== undefined) {
    return actionTokenLoad;
  }
  const load = loadActionToken(context);
  actionTokenLoad = load;
  // A failed read is tried again by the next notification.
  load.catch((): void => {
    if (actionTokenLoad === load) {
      actionTokenLoad = undefined;
    }
  });
  return load;
}

// GSKV keeps the token safe for the window and the background check, which
// run in separate processes; XML preferences must not be shared that way.
// A system without GSKV keeps the XML store.
function actionTokenOptions(): preferences.Options {
  if (preferences.isStorageTypeSupported(preferences.StorageType.GSKV)) {
    return {
      name: SHARED_ACTION_TOKEN_STORE,
      storageType: preferences.StorageType.GSKV,
    };
  }
  return { name: ACTION_TOKEN_STORE };
}

async function loadActionToken(context: common.Context): Promise<string> {
  const store = await preferences.getPreferences(context, actionTokenOptions());
  let token = (await store.get(ACTION_TOKEN_KEY, '')) as string;
  if (token.length === 0) {
    token = util.generateRandomUUID(true);
    await store.put(ACTION_TOKEN_KEY, token);
    await store.flush();
  }
  return token;
}

export async function storedActionToken(context: common.Context): Promise<string> {
  const store = await preferences.getPreferences(context, actionTokenOptions());
  return (await store.get(ACTION_TOKEN_KEY, '')) as string;
}

export async function publishNotification(
  context: common.Context, bundleName: string, abilityName: string, json: string): Promise<void> {
  try {
    const request = JSON.parse(json) as NotifyRequest;
    const id = request.id;
    const token = await actionToken(context);
    const opening = wantAgent.getWantAgent({
      wants: [{
        bundleName,
        abilityName,
        parameters: {
          flectar_payload: request.open,
        },
      }],
      actionType: wantAgent.OperationType.START_ABILITY,
      requestCode: id,
    });
    const actions = request.actions.slice(0, 3);
    // Start every button's agent now; awaiting them below overlaps the calls
    // instead of paying for one round trip after another.
    const actionAgents = actions.map(
      (action: NotifyAction, index: number) =>
        wantAgent.getWantAgent({
          wants: [{
            bundleName,
            // Buttons run headless through the action ability; a tap still
            // opens EntryAbility.
            abilityName: 'NotificationActionAbility',
            parameters: {
              flectar_payload: action.payload,
              flectar_action_token: token,
            },
          }],
          actionType: wantAgent.OperationType.START_ABILITY,
          requestCode: requestCode(action.payload, index),
        }));
    const openingAgent = await opening;
    const actionButtons: notificationManager.NotificationActionButton[] = [];
    for (let index = 0; index < actions.length; index++) {
      const actionAgent = await actionAgents[index];
      actionButtons.push({ title: actions[index].title, wantAgent: actionAgent });
    }
    const preview = request.preview.trim();
    // A 2in1's compact notification card shows only the title and text; it
    // does not surface additionalText unless the card is expanded, and the
    // card offers no obvious expand affordance. Put the preview into the
    // text there so the collapsed card carries it. Phones and tablets keep
    // the standard layout, and this publisher is OHOS-only.
    const compact_preview = deviceInfo.deviceType === '2in1' && preview.length > 0;
    const normal: notificationManager.NotificationBasicContent = {
      title: request.title,
      text: compact_preview ? `${request.body}\n${preview}` : request.body,
    };
    if (preview.length > 0 && !compact_preview) {
      normal.additionalText = preview;
    }
    const notification: notificationManager.NotificationRequest = {
      id,
      // Keep the social slot so the banner, lock screen and status bar stay;
      // a quiet notification is turned down through notificationFlags below.
      notificationSlotType: notificationManager.SlotType.SOCIAL_COMMUNICATION,
      content: {
        notificationContentType:
          notificationManager.ContentType.NOTIFICATION_CONTENT_BASIC_TEXT,
        normal,
      },
      wantAgent: openingAgent,
      groupName: request.group,
      tapDismissed: true,
    };
    if (actionButtons.length > 0) {
      notification.actionButtons = actionButtons;
    }
    if (request.expiresAt > Date.now()) {
      notification.autoDeletedTime = request.expiresAt;
    }
    // notificationFlags is writable from API 23. Below it the system's own
    // notification settings decide whether there is a sound.
    if (!request.sound && deviceInfo.sdkApiVersion >= 23) {
      notification.notificationFlags = {
        soundEnabled: NOTIFICATION_FLAG_CLOSE,
      };
    }
    await notificationManager.publish(notification);
    hilog.info(0x0000, LOG_TAG, 'notification published');
  } catch (error) {
    hilog.error(0x0000, LOG_TAG, 'notification failed: %{public}d',
      (error as BusinessError).code);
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
