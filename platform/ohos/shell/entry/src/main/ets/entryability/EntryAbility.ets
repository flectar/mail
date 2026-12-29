import { AbilityConstant, Configuration, ConfigurationConstant, UIAbility, Want } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { workScheduler } from '@kit.BackgroundTasksKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { keepMailtoLink } from '../common/MailtoLinks';
import { keepSharedContent, SharedContent } from '../common/SharedContent';
import { storedActionToken } from '../common/NotificationPublisher';

const TAG = 'FlectarOhos';

export default class EntryAbility extends UIAbility {
  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    this.deliverMailto(want);
    this.deliverNotification(want).catch((error: BusinessError): void => {
      hilog.error(0x0000, TAG, 'notification payload failed: %{public}s', error.message);
    });
    this.deliverOAuth(want);
    this.deliverShared(want);
  }

  onNewWant(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    this.deliverMailto(want);
    this.deliverNotification(want).catch((error: BusinessError): void => {
      hilog.error(0x0000, TAG, 'notification payload failed: %{public}s', error.message);
    });
    this.deliverOAuth(want);
    this.deliverShared(want);
  }

  // The browser returns a Microsoft sign-in to the app's custom scheme. Keep
  // it for a page still loading, and hand it to one already listening. The
  // broker checks the state, so another app sending this URI cannot finish a
  // sign-in it does not know.
  private deliverOAuth(want: Want): void {
    const uri = want.uri;
    if (typeof uri !== 'string' || !uri.startsWith('msauth.com.flectar.mail://auth')) {
      return;
    }
    AppStorage.setOrCreate('flectarOAuthRedirect', uri);
    this.context.eventHub.emit('flectarOAuthRedirect', uri);
  }

  // Another app shared text, a link or files through the system share sheet.
  // Copying the files and opening the composer happen in the page once its
  // native module is ready; keep the URIs until then.
  private deliverShared(want: Want): void {
    const action = want.action;
    if (action !== 'ohos.want.action.sendData'
      && action !== 'ohos.want.action.sendMultipleData') {
      return;
    }
    const json = this.readShared(want);
    if (json.length === 0) {
      return;
    }
    keepSharedContent(json);
    this.context.eventHub.emit('flectarSharedContent', json);
  }

  // Read what the system share sheet put in the Want. Sources disagree on
  // parameter names, so accept the documented Share Kit key and the common
  // aliases, and fall back to a file URI in `want.uri`.
  private readShared(want: Want): string {
    let text = '';
    let subject = '';
    const uris: string[] = [];
    const params = want.parameters;
    if (params !== undefined) {
      const textKeys: string[] = [
        'ohos.extra.param.key.share_text',
        'shareText',
        'ohos.want.params.TEXT',
        'ohos.extra.param.key.shareText',
        'content',
        'ability.params.text',
      ];
      for (const key of textKeys) {
        const value = params[key];
        if (typeof value === 'string' && value.trim().length > 0) {
          text = value;
          break;
        }
      }
      const subjectKeys: string[] = [
        'ohos.extra.param.key.contentTitle',
        'shareTitle',
        'subject',
        'ohos.extra.param.key.shareAbstract',
      ];
      for (const key of subjectKeys) {
        const value = params[key];
        if (typeof value === 'string' && value.trim().length > 0) {
          subject = value;
          break;
        }
      }
      const streamKeys: string[] = [
        'ability.params.stream',
        'ohos.extra.param.key.stream',
        'ability.params.uri',
        'ohos.extra.param.key.uri',
      ];
      for (const key of streamKeys) {
        const stream = params[key];
        if (Array.isArray(stream)) {
          for (const item of stream as string[]) {
            if (typeof item === 'string' && item.length > 0 && uris.indexOf(item) < 0) {
              uris.push(item);
            }
          }
        } else if (typeof stream === 'string' && stream.length > 0 && uris.indexOf(stream) < 0) {
          uris.push(stream);
        }
      }
    }
    const uri = want.uri;
    if (typeof uri === 'string' && uri.length > 0) {
      if (uri.startsWith('file://') || uri.startsWith('datashare://')
        || uri.startsWith('content://')) {
        if (uris.indexOf(uri) < 0) {
          uris.push(uri);
        }
      } else if (text.length === 0) {
        text = uri;
      }
    }
    if (text.length === 0 && subject.length === 0 && uris.length === 0) {
      return '';
    }
    const content: SharedContent = { subject: subject, text: text, uris: uris };
    return JSON.stringify(content);
  }

  // A mailto: link from another app or the system browser reaches the
  // ability as its Want URI. Keep it for a page that is still loading and
  // emit it to one already listening; the native side validates and parses
  // it before opening the composer.
  private deliverMailto(want: Want): void {
    const uri = want.uri;
    if (typeof uri !== 'string' || !uri.toLowerCase().startsWith('mailto:')) {
      return;
    }
    hilog.info(0x0000, TAG, 'mailto link received');
    keepMailtoLink(uri);
    this.context.eventHub.emit('flectarMailtoLink', uri);
  }

  // A notification's tap or button carries the shared app's payload in the
  // Want. Keep it for a page that is still being created, and hand it to one
  // that is already listening. Any app can start this exported ability, so a
  // payload is allowed to open only unless it also carries the secret a
  // button's WantAgent was given.
  private async deliverNotification(want: Want): Promise<void> {
    const parameters = want.parameters;
    const payload = parameters ? parameters['flectar_payload'] : undefined;
    if (typeof payload !== 'string' || payload.length === 0) {
      return;
    }
    const token = parameters ? parameters['flectar_action_token'] : undefined;
    let actionsAllowed = false;
    if (typeof token === 'string' && token.length > 0) {
      try {
        const stored = await storedActionToken(this.context);
        actionsAllowed = stored.length > 0 && token === stored;
      } catch (error) {
        hilog.error(0x0000, TAG, 'notification token read failed: %{public}s',
          (error as BusinessError).message);
      }
    }
    const openOnly = !actionsAllowed;
    AppStorage.setOrCreate('flectarNotificationPayload', payload);
    AppStorage.setOrCreate('flectarNotificationOpenOnly', openOnly);
    this.context.eventHub.emit('flectarNotificationPayload', payload, openOnly);
  }

  onForeground(): void {
    // The page reports the active state to Rust and refreshes what the system
    // allows while the app is in front.
    this.context.eventHub.emit('flectarForeground');
  }

  onBackground(): void {
    // The page releases any preview resources when this event arrives; using
    // the ability lifecycle covers background paths that onPageHide misses.
    this.context.eventHub.emit('flectarBackground');
  }

  // The page forwards memory levels to Rust, which frees caches it can
  // rebuild. Every ability and stage receives each level, so only this one
  // handles them, and it returns at once: the release runs in Rust.
  onMemoryLevel(level: AbilityConstant.MemoryLevel): void {
    this.context.eventHub.emit('flectarMemoryLevel', level);
  }

  onConfigurationUpdate(newConfig: Configuration): void {
    // The ArkUI page watches this AppStorage value and reports the new
    // light/dark preference to Slint.
    AppStorage.setOrCreate(
      'flectarColorMode',
      newConfig.colorMode ?? ConfigurationConstant.ColorMode.COLOR_MODE_NOT_SET);
  }

  // The window is about to open its own mail store. Stop a background check
  // that may hold the cross-process store lock first; the native side waits
  // for that lock before opening the store. `needCancel` false stops only the
  // current run, leaving the repeating schedule intact.
  private stopRunningCheck(): void {
    try {
      const work: workScheduler.WorkInfo = {
        workId: 1001,
        bundleName: this.context.abilityInfo.bundleName,
        abilityName: 'WorkSchedulerAbility',
        isPersisted: true,
        isRepeat: true,
        repeatCycleTime: 20 * 60 * 1000,
        networkType: workScheduler.NetworkType.NETWORK_TYPE_ANY,
      };
      workScheduler.stopWork(work, false);
    } catch (error) {
      hilog.info(0x0000, TAG, 'no running background check to stop: %{public}s',
        (error as BusinessError).message);
    }
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    this.stopRunningCheck();
    windowStage.loadContent('pages/Index', (err: BusinessError) => {
      if (err.code) {
        hilog.error(0x0000, TAG, 'loadContent failed: %{public}s', JSON.stringify(err));
      }
    });
  }
}
