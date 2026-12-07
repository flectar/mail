import { AbilityConstant, Configuration, ConfigurationConstant, UIAbility, Want } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { BusinessError } from '@kit.BasicServicesKit';

const TAG = 'FlectarOhos';

export default class EntryAbility extends UIAbility {
  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    this.deliverNotification(want);
  }

  onNewWant(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    this.deliverNotification(want);
  }

  // A notification's tap or button carries the shared app's payload in the
  // Want. Keep it for a page that is still being created, and hand it to one
  // that is already listening.
  private deliverNotification(want: Want): void {
    const parameters = want.parameters;
    const payload = parameters ? parameters['flectar_payload'] : undefined;
    if (typeof payload !== 'string' || payload.length === 0) {
      return;
    }
    AppStorage.setOrCreate('flectarNotificationPayload', payload);
    this.context.eventHub.emit('flectarNotificationPayload', payload);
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
