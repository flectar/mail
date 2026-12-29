// A notification button's action runs here without loading the mail window.
// The exported ability accepts a payload only with the install's random action
// token, then asks the headless native module to save the action and closes.

import { AbilityConstant, UIAbility, Want } from '@kit.AbilityKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import flectar from 'libflectar_mail_ohos.so';
import { storedActionToken } from '../common/NotificationPublisher';

const LOG_TAG = 'FlectarOhos';

interface FlectarActionModule {
  respondNotification?: (payload: string) => Promise<void>;
}

export default class NotificationActionAbility extends UIAbility {
  onCreate(want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    this.handle(want).catch((error: BusinessError): void => {
      hilog.error(0x0000, LOG_TAG, 'notification action failed: %{public}s',
        error.message ?? String(error));
    });
  }

  onNewWant(want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    this.handle(want).catch((error: BusinessError): void => {
      hilog.error(0x0000, LOG_TAG, 'notification action failed: %{public}s',
        error.message ?? String(error));
    });
  }

  private async handle(want: Want): Promise<void> {
    try {
      const parameters = want.parameters;
      const payload = parameters ? parameters['flectar_payload'] : undefined;
      const token = parameters ? parameters['flectar_action_token'] : undefined;
      if (typeof payload !== 'string' || payload.length === 0
        || typeof token !== 'string' || token.length === 0) {
        return;
      }
      const stored = await storedActionToken(this.context);
      if (stored.length === 0 || stored !== token) {
        hilog.warn(0x0000, LOG_TAG, 'notification action token rejected');
        return;
      }
      const module = flectar as FlectarActionModule;
      if (module.respondNotification !== undefined) {
        await module.respondNotification(payload);
      } else {
        hilog.error(0x0000, LOG_TAG, 'native module has no respondNotification');
      }
    } finally {
      this.context.terminateSelf().catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG, 'action ability could not finish: %{public}s',
          error.message ?? String(error));
      });
    }
  }
}
