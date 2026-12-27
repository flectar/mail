import { i18n } from '@kit.LocalizationKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { hilog } from '@kit.PerformanceAnalysisKit';

const LOG_TAG = 'FlectarOhos';

// The languages chosen in the system's settings for the native module, best
// first and separated by commas. The system's locale leads, since it's the
// first language with the region, which the date formats go by. Its successor
// getSystemLocaleInstance needs API 20, and the OpenHarmony build runs on 18.
export function systemLanguages(): string {
  try {
    return [i18n.System.getSystemLocale(), ...i18n.System.getPreferredLanguageList()].join(',');
  } catch (error) {
    hilog.error(0x0000, LOG_TAG, 'could not read the system languages: %{public}s',
      (error as BusinessError).message);
    return '';
  }
}
