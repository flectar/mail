import { AbilityConstant, Configuration, ConfigurationConstant, UIAbility, Want } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { storedActionToken } from '../common/NotificationPublisher';

const TAG = 'FlectarOhos';

export default class EntryAbility extends UIAbility {
  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    this.deliverMailto(want);
    this.deliverNotification(want).catch((error: BusinessError): void => {
      hilog.error(0x0000, TAG, 'notification payload failed: %{public}s', error.message);
    });
    this.deliverOAuth(want);
  }

  onNewWant(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    this.deliverMailto(want);
    this.deliverNotification(want).catch((error: BusinessError): void => {
      hilog.error(0x0000, TAG, 'notification payload failed: %{public}s', error.message);
    });
    this.deliverOAuth(want);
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
    const queued = AppStorage.get<string[]>('flectarMailtoLinks') ?? [];
    if (queued.length < 16) {
      AppStorage.setOrCreate('flectarMailtoLinks', queued.concat([uri]));
    }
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

  onWindowStageCreate(windowStage: window.WindowStage): void {
    windowStage.loadContent('pages/Index', (err: BusinessError) => {
      if (err.code) {
        hilog.error(0x0000, TAG, 'loadContent failed: %{public}s', JSON.stringify(err));
      }
    });
  }
}
