// The headless check the system runs when its WorkScheduler conditions are
// met. It imports the same native module as the page without an XComponent;
// the module then only exports the errand functions, and the shared app runs
// a mail check against the same app-private store.

import { WorkSchedulerExtensionAbility, workScheduler } from '@kit.BackgroundTasksKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { notificationManager } from '@kit.NotificationKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import flectar from 'libflectar_mail_ohos.so';
import { publishNotification, setBadge, withdrawNotifications } from '../common/NotificationPublisher';
import { systemLanguages } from '../common/SystemLanguages';

const LOG_TAG = 'FlectarOhos';

interface FlectarHeadless {
  setSystemLanguages?: (languages: string) => void;
  setBridge?: (bridge: HeadlessBridge) => void;
  setNotificationAvailability?: (state: number) => void;
  checkForMail?: (workId: number) => Promise<boolean>;
  stopCheck?: (workId: number) => void;
}

interface HeadlessBridge {
  notify: (json: string) => void;
  withdrawNotifications: (ids: string) => void;
  setBadge: (count: number) => void;
  checksWanted: () => void;
}

export default class WorkSchedulerAbility extends WorkSchedulerExtensionAbility {
  private pendingPublishes: Promise<void>[] = [];

  onWorkStart(work: workScheduler.WorkInfo): void {
    this.runCheck(work);
  }

  // Wait until every notification queued by the check has been handed to
  // NotificationKit. `checkForMail` resolves on the JS thread after the worker
  // finishes; a couple of quiet event-loop turns let its queued bridge calls
  // run and collect their publishes before the extension stops the work.
  private async waitForPublishes(): Promise<void> {
    let quiet = 0;
    while (quiet < 2) {
      await new Promise<void>((resolve) => {
        setTimeout(() => resolve(), 0);
      });
      if (this.pendingPublishes.length === 0) {
        quiet++;
        continue;
      }
      quiet = 0;
      const batch = this.pendingPublishes;
      this.pendingPublishes = [];
      await Promise.all(batch);
    }
  }

  private async runCheck(work: workScheduler.WorkInfo): Promise<void> {
    this.pendingPublishes = [];
    let every = false;
    let failure: BusinessError | undefined = undefined;
    hilog.info(0x0000, LOG_TAG, 'background check starting: %{public}d', work.workId);
    try {
      const module = flectar as FlectarHeadless;
      const bundleName = this.context.applicationInfo.name;
      // The notification publisher needs the ability a tap opens; the page's
      // entry ability is fixed in module.json5.
      const bridge: HeadlessBridge = {
        notify: (json: string): void => {
          this.pendingPublishes.push(
            publishNotification(this.context, bundleName, 'EntryAbility', json)
              .catch((): void => {}));
        },
        withdrawNotifications: (ids: string): void => {
          withdrawNotifications(ids);
        },
        setBadge: (count: number): void => {
          setBadge(count);
        },
        // The window owns the schedule; a check never reschedules itself.
        checksWanted: (): void => {},
      };
      module.setSystemLanguages?.(systemLanguages());
      module.setBridge?.(bridge);
      module.setNotificationAvailability?.(
        notificationManager.isNotificationEnabledSync() ? 1 : 2);
      const check = module.checkForMail;
      if (check !== undefined) {
        every = await check(work.workId);
      } else {
        hilog.error(0x0000, LOG_TAG, 'native module has no checkForMail');
      }
    } catch (error) {
      failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'background check failed: %{public}s', failure.message);
    } finally {
      try {
        await this.waitForPublishes();
      } catch (error) {
        hilog.error(0x0000, LOG_TAG, 'background notifications failed: %{public}s',
          (error as BusinessError).message);
      }
      if (failure === undefined) {
        hilog.info(0x0000, LOG_TAG, 'background check finished: every=%{public}d',
          every ? 1 : 0);
      }
      // The system holds the extension open for its two-minute budget unless
      // the run ends here. `needCancel` false stops only this run, so the
      // repeating schedule stays. The WorkInfo from the callback carries
      // fields, such as `parameters`, that the API doesn't take back, so
      // name the task with the fields that identify it.
      try {
        const stopping: workScheduler.WorkInfo = {
          workId: work.workId,
          bundleName: work.bundleName,
          abilityName: work.abilityName,
          // The API refuses a WorkInfo without a condition.
          networkType: work.networkType ??
            workScheduler.NetworkType.NETWORK_TYPE_ANY,
        };
        workScheduler.stopWork(stopping, false);
      } catch (error) {
        hilog.error(0x0000, LOG_TAG, 'background check stop failed: %{public}s',
          (error as BusinessError).message);
      }
    }
  }

  onWorkStop(work: workScheduler.WorkInfo): void {
    hilog.info(0x0000, LOG_TAG, 'background check stopping: %{public}d', work.workId);
    try {
      const module = flectar as FlectarHeadless;
      module.stopCheck?.(work.workId);
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'background check stop failed: %{public}s',
        (error as BusinessError).message);
    }
  }
}
