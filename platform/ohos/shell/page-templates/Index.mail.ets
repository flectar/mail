import { abilityAccessCtrl, bundleManager, common, ConfigurationConstant, PermissionRequestResult, Permissions, Want } from '@kit.AbilityKit';
import { accessibility } from '@kit.AccessibilityKit';
import { BusinessError, deviceInfo, pasteboard } from '@kit.BasicServicesKit';
import { fileIo, fileUri, picker, statfs } from '@kit.CoreFileKit';
import { inputMethod } from '@kit.IMEKit';
import { image } from '@kit.ImageKit';
import { i18n } from '@kit.LocalizationKit';
import { notificationManager } from '@kit.NotificationKit';
import { workScheduler } from '@kit.BackgroundTasksKit';
import { preferences, unifiedDataChannel, uniformDataStruct, uniformTypeDescriptor } from '@kit.ArkData';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { Magnifier, window } from '@kit.ArkUI';
import { util } from '@kit.ArkTS';
import { copyFileBounded } from './FileStaging';
import { scanQr as scanWithKit } from './ScanQr';
import { keepMailtoLink, MAILTO_LINKS } from '../common/MailtoLinks';
import { keepSharedContent, SHARED_CONTENTS, SharedContent, takeSharedContent } from '../common/SharedContent';
import { QR_PHOTO, ScanTexts } from '../common/QrScan';
import { publishNotification, setBadge, withdrawNotifications } from '../common/NotificationPublisher';
import { systemLanguages } from '../common/SystemLanguages';

const LOG_TAG = 'FlectarOhos';
const PRIVACY_STORE = 'flectar_ohos';
const PRIVACY_KEY = 'privacy_accepted';
// The system reports "not enabled" both before the first prompt and after a
// refusal, so the page remembers that the prompt has already been shown.
const NOTIFICATION_ASKED_KEY = 'notification_asked';
// Lucide outline paths (ISC), drawn through Shape/Path so the gate uses the
// default palette in light and dark.
const CONSENT_SHIELD_PATH = 'M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z';
const CONSENT_X_PATH = 'M18 6 L6 18 M6 6 L18 18';
const CONSENT_CHECK_PATH = 'M20 6 L9 17 L5 12';
// The XComponent, as both its native id and its component id.
const SURFACE_ID = 'flectar_mail_surface';
// One document is copied for the Files pane, whose transfers stop here.
// Several are bounded by the free space alone, which a copy never takes
// below the reserve. The same limits apply on Android and iOS.
const SINGLE_DOCUMENT_LIMIT = 512 * 1024 * 1024;
const FREE_SPACE_RESERVE = 64 * 1024 * 1024;
// What other apps drag that holds no file to attach: text, links, HTML and
// pictures without a file.
const NOT_FILE_TYPES: string[] = [
  uniformTypeDescriptor.UniformDataType.TEXT,
  uniformTypeDescriptor.UniformDataType.PLAIN_TEXT,
  uniformTypeDescriptor.UniformDataType.HTML,
  uniformTypeDescriptor.UniformDataType.HYPERLINK,
  uniformTypeDescriptor.UniformDataType.OPENHARMONY_PIXEL_MAP,
];
const FOLDER_TYPES: string[] = [
  uniformTypeDescriptor.UniformDataType.FOLDER,
  uniformTypeDescriptor.UniformDataType.DIRECTORY,
];
// Answers to the native module's `readClipboard` request.
const CLIPBOARD_READ = 0;
const CLIPBOARD_REFUSED = 1;
const CLIPBOARD_FAILED = 2;
// A formatted paste takes at most 4 MiB of HTML (compose_paste.rs), and a
// string has at least as many UTF-8 bytes as UTF-16 units, so longer HTML is
// never copied into native memory. The paste then uses the text.
const CLIPBOARD_HTML_LIMIT = 4 * 1024 * 1024;
// The native side drops a larger staged PNG; don't write one it won't use.
const CLIPBOARD_IMAGE_LIMIT = 32 * 1024 * 1024;
// The composer refuses a picture with either side longer than this
// (rich_compose.rs); checking before packing avoids encoding one it drops.
const CLIPBOARD_IMAGE_MAX_SIDE = 16_384;
const READ_PASTEBOARD: Permissions = 'ohos.permission.READ_PASTEBOARD';
// A read refused this soon after a Paste from the input method came from it.
const IME_PASTE_WINDOW = 2000;
// Services the native module invokes from Rust; the closures run on the ArkTS
// UI thread through a thread-safe function. `pickOpen`/`pickSave` are
// request/response: the page reports the outcome through `submitBridgeResult`.
interface FlectarBridge {
  openUrl: (url: string) => void;
  pickOpen: (requestId: number) => void;
  pickOpenMany: (requestId: number, limit: number) => void;
  pickSave: (requestId: number, sourcePath: string, suggestedName: string) => void;
  scanQr: (requestId: number, title: string, photo: string, picture: string) => void;
  showIme: (password: boolean, reason: number) => void;
  imeUpdateCursor: (left: number, top: number, width: number, height: number) => void;
  hideIme: () => void;
  readClipboard: (requestId: number) => void;
  notify: (request: string) => void;
  withdrawNotifications: (ids: string) => void;
  setBadge: (count: number) => void;
  checksWanted: (wanted: boolean) => void;
  withdrawPrivacyConsent: () => void;
  requestNotificationPermission: () => void;
  openNotificationSettings: () => void;
  setAppPreferredLanguage: (language: string) => void;
  setAppIcon: (icon: string) => void;
  showMagnifier: (visible: boolean, x: number, y: number) => void;
}

interface ImeCursor {
  left: number;
  top: number;
  width: number;
  height: number;
}

interface StagedFile {
  path: string;
  name: string;
  size: number;
}

// A file another app dropped, opened while the drop lets the app read it.
interface DroppedFile {
  file: fileIo.File;
  name: string;
}

// The exports of the native XComponent module (`onLoad` hands them over).
interface FlectarNativeModule {
  setSystemLanguages?: (languages: string) => void;
  setBridge?: (bridge: FlectarBridge) => void;
  submitBridgeResult?: (requestId: number, path: string, name: string, error: string) => boolean;
  pickerClosed?: (requestId: number) => void;
  imeCommit?: (text: string) => void;
  imeDelete?: (count: number) => void;
  imeFunction?: (key: number) => void;
  imeExtendAction?: (action: number) => void;
  setColorScheme?: (dark: boolean) => void;
  suspendPreview?: () => void;
  memoryLevel?: (level: number) => void;
  reduceMotion?: (reduced: boolean) => void;
  clipboardResult?: (requestId: number, status: number, text: string, html: string,
    imagePath: string) => void;
  setNotificationAvailability?: (state: number) => void;
  notificationResponse?: (payload: string, openOnly: boolean) => void;
  mailtoLink?: (uri: string) => void;
  oauthRedirect?: (uri: string) => void;
  appSetActive?: (active: boolean) => void;
  dragHover?: (hovering: boolean) => void;
  filesDropped?: (filesJson: string) => void;
  dropFailed?: (message: string) => void;
  findQrCode?: (requestId: number, pixels: ArrayBuffer, width: number, height: number) => void;
  sharedReceived?: (json: string) => void;
}

@Entry
@Component
struct Index {
  private nativeModule: FlectarNativeModule | undefined = undefined;
  @StorageLink('flectarColorMode') @Watch('onColorModeChanged') colorMode: number =
    ConfigurationConstant.ColorMode.COLOR_MODE_NOT_SET;
  private imeAttached: boolean = false;
  private imeAttachPending: boolean = false;
  private imeFocused: boolean = false;
  // The keyboard type Slint asked for last, which a reattach uses even when
  // the attach for it failed.
  private imeRequestedPassword: boolean = false;
  // One reattach after the service dropped the client, until a field is
  // focused, the window is activated or a cursor update goes through again.
  private imeReattachTried: boolean = false;
  private imePasteAt: number = 0;
  private imePassword: boolean | undefined = undefined;
  private pendingImePassword: boolean | undefined = undefined;
  private pendingImeReason: inputMethod.RequestKeyboardReason | undefined = undefined;
  private observedWindow: window.Window | undefined = undefined;
  // The app is in front of the user. The ability and window lifecycle both
  // report it; the native side uses it for permission prompts and checks.
  private pageActive: boolean = false;
  private setAppActive(active: boolean): void {
    this.pageActive = active;
    this.nativeModule?.appSetActive?.(active);
  }
  // Moving the window moves the surface on the screen without a layout pass.
  private windowRectHandler = (_options: window.RectChangeOptions): void => {
    this.applyImeCursor();
  };
  private windowEventHandler = (type: window.WindowEventType): void => {
    if (type === window.WindowEventType.WINDOW_ACTIVE) {
      this.imeReattachTried = false;
      this.reattachIme();
      this.setAppActive(true);
      this.refreshNotificationAvailability();
    } else if (type === window.WindowEventType.WINDOW_INACTIVE
      || type === window.WindowEventType.WINDOW_HIDDEN) {
      this.setAppActive(false);
    }
  };
  private appForegroundHandler: () => void = (): void => {
    this.setAppActive(true);
    this.refreshNotificationAvailability();
  };
  private appBackgroundHandler: () => void = (): void => {
    this.setAppActive(false);
    this.applyMagnifier(false, 0, 0);
    this.nativeModule?.suspendPreview?.();
  };
  private oauthRedirectHandler = (uri: string): void => {
    if (this.nativeModule?.oauthRedirect !== undefined) {
      AppStorage.setOrCreate('flectarOAuthRedirect', '');
      this.nativeModule.oauthRedirect(uri);
    } else {
      AppStorage.setOrCreate('flectarOAuthRedirect', uri);
    }
  };
  private notificationResponseHandler = (payload: string, openOnly?: boolean): void => {
    // Only the ability's word lets a payload act; anything else only opens,
    // as on the native side.
    const only = openOnly !== false;
    if (this.nativeModule?.notificationResponse !== undefined) {
      // The native side owns the payload now; clear the copy that a later
      // XComponent load would otherwise run again.
      AppStorage.setOrCreate('flectarNotificationPayload', '');
      AppStorage.setOrCreate('flectarNotificationOpenOnly', true);
      this.nativeModule.notificationResponse(payload, only);
    } else {
      // The page is still waiting for the XComponent module; keep the click
      // and whether it may act until it installs the bridge.
      AppStorage.setOrCreate('flectarNotificationPayload', payload);
      AppStorage.setOrCreate('flectarNotificationOpenOnly', only);
    }
  };
  private sharedContentHandler: (json: string) => void = (json: string): void => {
    // Another app shared content while the page is up. The ability keeps the
    // payload queued until the page consumes it; drop the matching copy now.
    takeSharedContent(json);
    this.acceptShared(json).catch((error: BusinessError): void => {
      hilog.error(0x0000, LOG_TAG, 'shared content could not be opened: %{public}s',
        error.message ?? String(error));
    });
  };
  private mailtoHandler: (uri: string) => void = (uri: string): void => {
    // A mailto: link from the system, already while the app was running.
    // Take the matching queued copy so a later page load doesn't replay it.
    const queued = AppStorage.get<string[]>(MAILTO_LINKS) ?? [];
    const index = queued.indexOf(uri);
    if (index >= 0) {
      const next = queued.slice();
      next.splice(index, 1);
      AppStorage.setOrCreate(MAILTO_LINKS, next);
    }
    if (this.nativeModule?.mailtoLink !== undefined) {
      hilog.info(0x0000, LOG_TAG, 'mailto link handed to native');
      this.nativeModule.mailtoLink(uri);
    } else {
      // The page is still waiting for the XComponent module; keep the link
      // until the native module is ready.
      keepMailtoLink(uri);
    }
  };
  private memoryLevelHandler: (level: number) => void = (level: number): void => {
    this.nativeModule?.memoryLevel?.(level);
  };
  // The alternate icon Settings chose last ('' for the primary icon), and
  // whether a switch is under way.
  private wantedAppIcon: string = '';
  private switchingAppIcon: boolean = false;
  private dragHovering: boolean = false;
  private magnifierInstance: Magnifier | undefined = undefined;
  private magnifierBound: boolean = false;
  // Animation reduction in the accessibility settings, which apps can read
  // from API 23.
  private reduceMotionHandler: (reduced: boolean) => void = (reduced: boolean): void => {
    this.nativeModule?.reduceMotion?.(reduced);
  };
  private lastImeCursor: string = '';
  private pendingImeCursor: ImeCursor | undefined = undefined;
  private imeCursorRetries: number = 0;
  private appliedColorMode: number = -2;
  @State private privacyChecked: boolean = false;
  @State private privacyAccepted: boolean = false;
  private notificationAsked: boolean = false;
  private notificationPollTimer: number | undefined = undefined;
  private lastNotificationState: number = -1;
  private pasteboardAsking: boolean = false;
  private pasteboardSettingsOffered: boolean = false;
  aboutToAppear(): void {
    this.probeResources();
    this.loadPrivacyConsent();
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      AppStorage.setOrCreate('flectarColorMode', context.config.colorMode ?? -1);
      context.eventHub.on('flectarForeground', this.appForegroundHandler);
      context.eventHub.on('flectarBackground', this.appBackgroundHandler);
      context.eventHub.on('flectarMemoryLevel', this.memoryLevelHandler);
      context.eventHub.on('flectarNotificationPayload', this.notificationResponseHandler);
      context.eventHub.on('flectarMailtoLink', this.mailtoHandler);
      context.eventHub.on('flectarSharedContent', this.sharedContentHandler);
      context.eventHub.on('flectarOAuthRedirect', this.oauthRedirectHandler);
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'could not read the system color mode: %{public}s',
        (error as BusinessError).message);
    }
    if (deviceInfo.sdkApiVersion >= 23) {
      try {
        accessibility.onAnimationReduceStateChange(this.reduceMotionHandler);
      } catch (error) {
        hilog.error(0x0000, LOG_TAG, 'could not follow animation reduction: %{public}s',
          (error as BusinessError).message);
      }
    }
    this.cleanStagedPictures();
  }

  onColorModeChanged(): void {
    this.applySystemColorScheme(this.colorMode);
  }

  onPageShow(): void {
    this.applySystemColorScheme(this.colorMode);
    this.applyReduceMotion();
    this.observeWindow();
    this.setAppActive(true);
    this.refreshNotificationAvailability();
  }

  onPageHide(): void {
    this.setAppActive(false);
    this.applyMagnifier(false, 0, 0);
    this.nativeModule?.suspendPreview?.();
  }

  // The IME controller is process-scoped; its listeners capture this page, so
  // they are released when the page goes away (they are also re-registered
  // idempotently on every attach).
  aboutToDisappear(): void {
    if (this.notificationPollTimer !== undefined) {
      clearInterval(this.notificationPollTimer);
      this.notificationPollTimer = undefined;
    }
    try {
      const controller = inputMethod.getController();
      controller.off('insertText');
      controller.off('deleteLeft');
      controller.off('sendFunctionKey');
      controller.off('handleExtendAction');
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'IME listener cleanup failed: %{public}s',
        (error as BusinessError).message);
    }
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      context.eventHub.off('flectarForeground', this.appForegroundHandler);
      context.eventHub.off('flectarBackground', this.appBackgroundHandler);
      context.eventHub.off('flectarMemoryLevel', this.memoryLevelHandler);
      context.eventHub.off('flectarNotificationPayload', this.notificationResponseHandler);
      context.eventHub.off('flectarMailtoLink', this.mailtoHandler);
      context.eventHub.off('flectarSharedContent', this.sharedContentHandler);
      context.eventHub.off('flectarOAuthRedirect', this.oauthRedirectHandler);
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'background listener cleanup failed: %{public}s',
        (error as BusinessError).message);
    }
    if (deviceInfo.sdkApiVersion >= 23) {
      try {
        accessibility.offAnimationReduceStateChange(this.reduceMotionHandler);
      } catch (error) {
        hilog.error(0x0000, LOG_TAG, 'animation reduction listener cleanup failed: %{public}s',
          (error as BusinessError).message);
      }
    }
    this.releaseWindowObserver();
    this.imeAttached = false;
    this.imeAttachPending = false;
    this.imeFocused = false;
    this.imePassword = undefined;
    this.pendingImePassword = undefined;
    this.pendingImeReason = undefined;
    this.lastImeCursor = '';
    this.applyMagnifier(false, 0, 0);
  }

  build(): void {
    if (!this.privacyChecked) {
      Column() {
        LoadingProgress()
          .width(48)
          .height(48)
          .color(this.consentAccent())
      }
      .width('100%')
      .height('100%')
      .justifyContent(FlexAlign.Center)
      .backgroundColor(this.consentPageBackground())
    } else if (!this.privacyAccepted) {
      this.privacyConsentView()
    } else {
      Column() {
        XComponent({
          id: SURFACE_ID,
          type: XComponentType.SURFACE,
          libraryname: 'flectar_mail_ohos',
        })
          .id(SURFACE_ID)
          .width('100%')
          .height('100%')
          // Maximizing, restoring and split screen lay the surface out again.
          .onAreaChange((): void => {
            this.applyImeCursor();
          })
          .focusable(true)
          .defaultFocus(true)
          // The surface is one custom-drawn node to ArkUI. Give the reader a
          // name at least; controls inside Slint keep their own semantics.
          .accessibilityGroup(true)
          .accessibilityText($r('app.string.EntryAbility_label'))
          .accessibilityLevel('yes')
          .onLoad((context?: object): void => {
            if (context) {
              this.installBridge(context);
            }
          })
          .onDragEnter((event: DragEvent, _extraParams?: string): void => {
            this.setDragHover(this.dragHasFiles(event));
            this.acceptDrag(event);
          })
          .onDragMove((event: DragEvent, _extraParams?: string): void => {
            this.acceptDrag(event);
          })
          .onDragLeave((_event: DragEvent, _extraParams?: string): void => {
            this.setDragHover(false);
          })
          .onDrop((event: DragEvent, _extraParams?: string): void => {
            this.receiveDrop(event);
          })
      }
      .width('100%')
      .height('100%')
    }
  }

  private consentDarkMode(): boolean {
    return this.colorMode === ConfigurationConstant.ColorMode.COLOR_MODE_DARK;
  }

  private consentPageBackground(): string {
    return this.consentDarkMode() ? '#111213' : '#f2f2f0';
  }

  private consentSurface(): string {
    return this.consentDarkMode() ? '#18191a' : '#ffffff';
  }

  private consentTextColor(): string {
    return this.consentDarkMode() ? '#f3f3f2' : '#202120';
  }

  private consentSecondaryColor(): string {
    return this.consentDarkMode() ? '#a0a19e' : '#72736f';
  }

  private consentBorderColor(): string {
    return this.consentDarkMode() ? '#292a2b' : '#d9d9d6';
  }

  private consentBorderSubtleColor(): string {
    return this.consentDarkMode() ? '#232425' : '#e6e6e2';
  }

  private consentAccent(): string {
    return this.consentDarkMode() ? '#5ca3ff' : '#0969da';
  }

  private consentAccentSoft(): string {
    return this.consentDarkMode() ? '#26364a' : '#dcecff';
  }

  private consentPrimary(): string {
    return '#0969da';
  }

  @Builder
  consentShieldIcon(): void {
    Shape() {
      Path({ width: 24, height: 24, commands: CONSENT_SHIELD_PATH })
        .fill(Color.Transparent)
        .stroke(this.consentAccent())
        .strokeWidth(2)
        .strokeLineCap(LineCapStyle.Round)
        .strokeLineJoin(LineJoinStyle.Round)
    }
    .viewPort({ x: 0, y: 0, width: 24, height: 24 })
    .width(18)
    .height(18)
  }

  @Builder
  consentDeclineIcon(): void {
    Shape() {
      Path({ width: 24, height: 24, commands: CONSENT_X_PATH })
        .fill(Color.Transparent)
        .stroke(this.consentSecondaryColor())
        .strokeWidth(2)
        .strokeLineCap(LineCapStyle.Round)
        .strokeLineJoin(LineJoinStyle.Round)
    }
    .viewPort({ x: 0, y: 0, width: 24, height: 24 })
    .width(18)
    .height(18)
  }

  @Builder
  consentAgreeIcon(): void {
    Shape() {
      Path({ width: 24, height: 24, commands: CONSENT_CHECK_PATH })
        .fill(Color.Transparent)
        .stroke('#ffffff')
        .strokeWidth(2)
        .strokeLineCap(LineCapStyle.Round)
        .strokeLineJoin(LineJoinStyle.Round)
    }
    .viewPort({ x: 0, y: 0, width: 24, height: 24 })
    .width(18)
    .height(18)
  }

  @Builder
  consentBulletIcon(): void {
    Shape() {
      Path({ width: 24, height: 24, commands: CONSENT_CHECK_PATH })
        .fill(Color.Transparent)
        .stroke(this.consentAccent())
        .strokeWidth(2)
        .strokeLineCap(LineCapStyle.Round)
        .strokeLineJoin(LineJoinStyle.Round)
    }
    .viewPort({ x: 0, y: 0, width: 24, height: 24 })
    .width(14)
    .height(14)
  }

  @Builder
  consentBullet(text: ResourceStr): void {
    Row({ space: 12 }) {
      Stack() {
        this.consentBulletIcon()
      }
      .width(24)
      .height(24)
      .borderRadius(12)
      .backgroundColor(this.consentAccentSoft())

      Text(text)
        .fontSize(14)
        .lineHeight(21)
        .fontColor(this.consentSecondaryColor())
        .layoutWeight(1)
    }
    .width('100%')
    .alignItems(VerticalAlign.Top)
  }

  @Builder
  privacyConsentView(): void {
    Column() {
      Scroll() {
        Row() {
          Column({ space: 0 }) {
            Image($r('app.media.start_icon'))
              .width(76)
              .height(76)
              .margin({ bottom: 18 })

            Text($r('app.string.privacy_consent_title'))
              .fontSize(28)
              .fontWeight(700)
              .fontColor(this.consentTextColor())
              .textAlign(TextAlign.Center)
              .width('100%')

            Text($r('app.string.privacy_consent_intro'))
              .fontSize(15)
              .lineHeight(23)
              .fontColor(this.consentSecondaryColor())
              .textAlign(TextAlign.Center)
              .width('100%')
              .margin({ top: 8, bottom: 24 })

            Column({ space: 14 }) {
              this.consentBullet($r('app.string.privacy_consent_bullet_local'))
              this.consentBullet($r('app.string.privacy_consent_bullet_clipboard'))
              this.consentBullet($r('app.string.privacy_consent_bullet_withdraw'))
            }
            .width('100%')
            .padding(20)
            .backgroundColor(this.consentSurface())
            .borderRadius(12)
            .borderWidth(1)
            .borderColor(this.consentBorderSubtleColor())

            Button() {
              Row({ space: 8 }) {
                this.consentShieldIcon()
                Text($r('app.string.privacy_consent_view_policy'))
                  .fontSize(14)
                  .fontWeight(500)
                  .fontColor(this.consentAccent())
                  .textAlign(TextAlign.Center)
                  .maxLines(2)
                  .textOverflow({ overflow: TextOverflow.Ellipsis })
              }
              .width('100%')
              .justifyContent(FlexAlign.Center)
            }
            .width('100%')
            .height(46)
            .padding({ left: 12, right: 12 })
            .type(ButtonType.Normal)
            .backgroundColor(this.consentAccentSoft())
            .borderRadius(8)
            .margin({ top: 20 })
            .onClick((): void => {
              this.openPrivacyPolicy();
            })

            Row({ space: 8 }) {
              Button() {
                Row({ space: 6 }) {
                  this.consentDeclineIcon()
                  Text($r('app.string.privacy_consent_decline'))
                    .fontSize(14)
                    .fontWeight(500)
                    .fontColor(this.consentSecondaryColor())
                    .textAlign(TextAlign.Center)
                    .maxLines(2)
                    .textOverflow({ overflow: TextOverflow.Ellipsis })
                }
                .width('100%')
                .justifyContent(FlexAlign.Center)
              }
              .layoutWeight(1)
              .height(50)
              .padding({ left: 8, right: 8 })
              .type(ButtonType.Normal)
              .backgroundColor(this.consentSurface())
              .borderRadius(8)
              .borderWidth(1)
              .borderColor(this.consentBorderColor())
              .onClick((): void => {
                this.declinePrivacy();
              })

              Button() {
                Row({ space: 6 }) {
                  this.consentAgreeIcon()
                  Text($r('app.string.privacy_consent_agree'))
                    .fontSize(14)
                    .fontWeight(600)
                    .fontColor('#ffffff')
                    .textAlign(TextAlign.Center)
                    .maxLines(2)
                    .textOverflow({ overflow: TextOverflow.Ellipsis })
                }
                .width('100%')
                .justifyContent(FlexAlign.Center)
              }
              .layoutWeight(1)
              .height(50)
              .padding({ left: 8, right: 8 })
              .type(ButtonType.Normal)
              .backgroundColor(this.consentPrimary())
              .borderRadius(8)
              .onClick((): void => {
                this.acceptPrivacy();
              })
            }
            .width('100%')
            .margin({ top: 10 })
          }
          .width('100%')
          .constraintSize({ maxWidth: 560 })
          .alignItems(HorizontalAlign.Center)
          .padding({ left: 24, right: 24, top: 36, bottom: 28 })
        }
        .width('100%')
        .justifyContent(FlexAlign.Center)
      }
      .width('100%')
      .layoutWeight(1)
      .scrollBar(BarState.Off)
    }
    .width('100%')
    .height('100%')
    .backgroundColor(this.consentPageBackground())
    .alignItems(HorizontalAlign.Center)
  }

  private privacyLanguage(): string {
    try {
      // HarmonyOS returns BCP-47 tags ("zh-Hant-HK"); normalize the separator
      // so the Traditional checks also match plain region tags.
      const language = i18n.System.getAppPreferredLanguage()
        .toLowerCase()
        .split('-')
        .join('_');
      // Traditional Chinese falls back to English in the app; keep the policy
      // link on the same language as the consent text.
      if (language.includes('hant') || language.startsWith('zh_tw')
        || language.startsWith('zh_hk') || language.startsWith('zh_mo')) {
        return 'en';
      }
      if (language.startsWith('zh')) {
        return 'zh_Hans';
      }
      if (language.startsWith('tr')) {
        return 'tr';
      }
      if (language.startsWith('es')) {
        return 'es';
      }
      if (language.startsWith('ru')) {
        return 'ru';
      }
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'could not read the app language: %{public}s',
        (error as BusinessError).message);
    }
    return 'en';
  }

  private privacyPolicyUrl(): string {
    const language = this.privacyLanguage();
    if (language === 'zh_Hans') {
      return 'https://flectar.com/zh-hans/mail/privacy/';
    }
    if (language === 'tr') {
      return 'https://flectar.com/tr/mail/privacy/';
    }
    if (language === 'es') {
      return 'https://flectar.com/es/mail/privacy/';
    }
    if (language === 'ru') {
      return 'https://flectar.com/ru/mail/privacy/';
    }
    return 'https://flectar.com/mail/privacy/';
  }

  private openPrivacyPolicy(): void {
    this.openUrl(this.privacyPolicyUrl());
  }

  private async loadPrivacyConsent(): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const store = await preferences.getPreferences(context, PRIVACY_STORE);
      this.privacyAccepted = (await store.get(PRIVACY_KEY, false)) as boolean;
      this.notificationAsked = (await store.get(NOTIFICATION_ASKED_KEY, false)) as boolean;
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'privacy preferences unavailable: %{public}s',
        (error as BusinessError).message);
      this.privacyAccepted = false;
    } finally {
      this.privacyChecked = true;
      // The persisted "asked" flag decides whether an off system switch means
      // "denied"; refresh once it has loaded, not only on page show.
      this.refreshNotificationAvailability();
    }
  }

  private async acceptPrivacy(): Promise<void> {
    let stored = false;
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const store = await preferences.getPreferences(context, PRIVACY_STORE);
      await store.put(PRIVACY_KEY, true);
      await store.flush();
      stored = true;
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'privacy consent could not be stored: %{public}s',
        (error as BusinessError).message);
    }
    if (stored) {
      this.privacyAccepted = true;
    }
  }

  private async withdrawPrivacy(): Promise<void> {
    let cleared = false;
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const store = await preferences.getPreferences(context, PRIVACY_STORE);
      await store.put(PRIVACY_KEY, false);
      await store.flush();
      cleared = true;
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'privacy consent could not be withdrawn: %{public}s',
        (error as BusinessError).message);
    }
    if (!cleared) {
      return;
    }
    this.privacyAccepted = false;
    this.declinePrivacy();
  }

  private declinePrivacy(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
    context.terminateSelf().catch((error: BusinessError): void => {
      hilog.error(0x0000, LOG_TAG, 'could not stop after declining privacy: %{public}s',
        error.message);
    });
  }

  // Diagnostic: resolves the app's own resources once per launch, so a hap
  // whose resource table failed to load is visible in hilog instead of only
  // showing up as a blank launcher icon. `app_name` lives in AppScope (outside
  // the module) and the ArkTS checker only sees module resources, so the probe
  // reads the module-scoped label instead — same table, same failure mode.
  private probeResources(): void {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const manager = context.resourceManager;
      const label = manager.getStringSync($r('app.string.EntryAbility_label').id);
      const icon = manager.getMediaContentSync($r('app.media.start_icon').id);
      hilog.info(0x0000, LOG_TAG, 'resource probe: app_name=%{public}s icon=%{public}d bytes',
        label, icon.byteLength);
    } catch (error) {
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'resource probe failed: %{public}d %{public}s',
        failure.code, failure.message);
    }
  }

  // Hand the ArkTS-side services to the native module: sign-in opens the
  // system browser with an implicit Want, and import/export opens the system
  // document picker — neither is reachable from native code directly.
  private installBridge(context: object): void {
    const nativeModule = context as FlectarNativeModule;
    if (nativeModule.setBridge === undefined) {
      hilog.error(0x0000, LOG_TAG, 'native module has no setBridge');
      return;
    }
    this.nativeModule = nativeModule;
    // The app waits for these before it builds its window.
    nativeModule.setSystemLanguages?.(systemLanguages());
    nativeModule.setBridge({
      openUrl: (url: string): void => {
        this.openUrl(url);
      },
      pickOpen: (requestId: number): void => {
        this.pickOpen(requestId);
      },
      pickOpenMany: (requestId: number, limit: number): void => {
        this.pickOpenMany(requestId, limit);
      },
      pickSave: (requestId: number, sourcePath: string, suggestedName: string): void => {
        this.pickSave(requestId, sourcePath, suggestedName);
      },
      scanQr: (requestId: number, title: string, photo: string, picture: string): void => {
        this.scanQr(requestId, { title: title, photo: photo, picture: picture });
      },
      showIme: (password: boolean, reason: number): void => {
        this.showIme(password, reason as inputMethod.RequestKeyboardReason);
      },
      imeUpdateCursor: (left: number, top: number, width: number, height: number): void => {
        this.imeUpdateCursor(left, top, width, height);
      },
      hideIme: (): void => {
        this.hideIme();
      },
      readClipboard: (requestId: number): void => {
        this.readClipboard(requestId);
      },
      notify: (request: string): void => {
        this.notify(request);
      },
      withdrawNotifications: (ids: string): void => {
        this.withdrawNotifications(ids);
      },
      setBadge: (count: number): void => {
        this.setBadge(count);
      },
      checksWanted: (wanted: boolean): void => {
        this.checksWanted(wanted);
      },
      withdrawPrivacyConsent: (): void => {
        this.withdrawPrivacy();
      },
      requestNotificationPermission: (): void => {
        this.requestNotificationPermission();
      },
      openNotificationSettings: (): void => {
        this.openNotificationSettings();
      },
      setAppPreferredLanguage: (language: string): void => {
        this.updateAppPreferredLanguage(language);
      },
      setAppIcon: (icon: string): void => {
        this.applyAppIcon(icon);
      },
      showMagnifier: (visible: boolean, x: number, y: number): void => {
        this.applyMagnifier(visible, x, y);
      },
    });
    this.applySystemColorScheme(this.colorMode);
    this.applyReduceMotion();
    this.observeWindow();
    this.refreshNotificationAvailability();
    this.deliverPendingNotification();
    this.deliverPendingMailto();
    this.deliverPendingShared();
    this.deliverPendingOAuthRedirect();
    this.nativeModule?.appSetActive?.(this.pageActive);
  }

  // Mailto links that arrived before the XComponent installed the bridge
  // wait in order; hand them all over now that the native module is ready.
  private deliverPendingMailto(): void {
    const pending = AppStorage.get<string[]>(MAILTO_LINKS);
    if (pending === undefined || pending.length === 0) {
      return;
    }
    if (this.nativeModule?.mailtoLink === undefined) {
      return;
    }
    AppStorage.setOrCreate(MAILTO_LINKS, []);
    for (const uri of pending) {
      hilog.info(0x0000, LOG_TAG, 'pending mailto link handed to native');
      this.nativeModule.mailtoLink(uri);
    }
  }

  // A share that launched the app waits until the native module is ready.
  private deliverPendingShared(): void {
    if (this.nativeModule?.sharedReceived === undefined) {
      return;
    }
    const pending = AppStorage.get<string[]>(SHARED_CONTENTS);
    if (pending === undefined || pending.length === 0) {
      return;
    }
    AppStorage.setOrCreate(SHARED_CONTENTS, []);
    for (const json of pending) {
      this.acceptShared(json).catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG, 'pending shared content could not be opened: %{public}s',
          error.message ?? String(error));
      });
    }
  }

  // Stage a shared payload's files into the app cache, then hand its text and
  // staged copies to the shared app as a new message. Files that can't be
  // read are left out rather than losing the share's text.
  private async acceptShared(json: string): Promise<void> {
    let payload: SharedContent;
    try {
      payload = JSON.parse(json) as SharedContent;
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'shared content was not valid JSON');
      return;
    }
    const native = this.nativeModule;
    if (native?.sharedReceived === undefined) {
      keepSharedContent(json);
      return;
    }
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
    const staged: StagedFile[] = [];
    try {
      let remaining = await this.checkRoom(context, 0, Number.MAX_SAFE_INTEGER);
      for (const uri of payload.uris ?? []) {
        try {
          const source = await fileIo.open(uri, fileIo.OpenMode.READ_ONLY);
          try {
            const size = (await fileIo.stat(source.fd)).size;
            if (size > remaining || size > SINGLE_DOCUMENT_LIMIT) {
              throw new Error('Shared file exceeds the transfer limit.');
            }
            const budget = Math.min(remaining, SINGLE_DOCUMENT_LIMIT);
            const file = await this.stageCopyOf(context, source.fd,
              this.pickerDisplayName(uri), budget);
            staged.push(file);
            remaining -= file.size;
          } finally {
            await fileIo.close(source);
          }
        } catch (error) {
          const failure = error as BusinessError;
          hilog.warn(0x0000, LOG_TAG, 'a shared file could not be opened: %{public}d',
            failure.code ?? 0);
        }
      }
      native.sharedReceived(JSON.stringify({
        subject: payload.subject ?? '',
        text: payload.text ?? '',
        files: staged,
      }));
    } catch (error) {
      this.discardStaged(staged);
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'shared files could not be staged: %{public}s',
        failure.message ?? String(error));
    }
  }

  private setDragHover(hovering: boolean): void {
    if (this.dragHovering === hovering) {
      return;
    }
    this.dragHovering = hovering;
    this.nativeModule?.dragHover?.(hovering);
  }

  // Whether a drag from another app may hold files: anything but text,
  // links, HTML, pictures without a file and folders. Its data can be read
  // only once it's dropped.
  private dragHasFiles(event: DragEvent): boolean {
    try {
      const types = Object.keys(event.getSummary().summary);
      return types.some((type: string): boolean =>
        NOT_FILE_TYPES.indexOf(type) < 0 && FOLDER_TYPES.indexOf(type) < 0);
    } catch (error) {
      return false;
    }
  }

  // A drag that holds files shows the copy badge; any other can't drop here.
  private acceptDrag(event: DragEvent): void {
    if (this.dragHovering) {
      event.setResult(DragResult.DROP_ENABLED);
      event.dragBehavior = DragBehavior.COPY;
    } else {
      event.setResult(DragResult.DROP_DISABLED);
    }
  }

  // The files of a drop: FileUri entries, as the drag guide reads them, or
  // the File records some apps send instead. Folders are left out.
  private droppedUris(event: DragEvent): string[] {
    const uris: string[] = [];
    let records: unifiedDataChannel.UnifiedRecord[] = [];
    try {
      records = event.getData().getRecords();
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'drop data unavailable: %{public}d', (error as BusinessError).code);
      return uris;
    }
    for (const record of records) {
      const uri = this.recordUri(record);
      if (uri.length > 0 && uris.indexOf(uri) < 0) {
        uris.push(uri);
      }
    }
    return uris;
  }

  private recordUri(record: unifiedDataChannel.UnifiedRecord): string {
    try {
      if (record.getTypes().indexOf(uniformTypeDescriptor.UniformDataType.FILE_URI) >= 0) {
        const entry = record.getEntry(uniformTypeDescriptor.UniformDataType.FILE_URI) as
          uniformDataStruct.FileUri;
        if (entry.oriUri.length > 0) {
          return FOLDER_TYPES.indexOf(entry.fileType) < 0 ? entry.oriUri : '';
        }
      }
    } catch (error) {
      // No FileUri entry: the record may be an older File one.
    }
    try {
      const type = record.getType();
      if (FOLDER_TYPES.indexOf(type) >= 0) {
        return '';
      }
      if (type === uniformTypeDescriptor.UniformDataType.FILE_URI) {
        const value = record.getValue();
        if (typeof value === 'string') {
          return value;
        }
      }
      // Pictures, videos and sounds name their file in a field of their own.
      let uri = '';
      if (type === uniformTypeDescriptor.UniformDataType.IMAGE) {
        uri = (record as unifiedDataChannel.Image).imageUri;
      } else if (type === uniformTypeDescriptor.UniformDataType.VIDEO) {
        uri = (record as unifiedDataChannel.Video).videoUri;
      } else if (type === uniformTypeDescriptor.UniformDataType.AUDIO) {
        uri = (record as unifiedDataChannel.Audio).audioUri;
      }
      const file = record as unifiedDataChannel.File;
      if ((uri === undefined || uri.length === 0) && typeof file.uri === 'string') {
        uri = file.uri;
      }
      if ((uri === undefined || uri.length === 0) && file.details !== undefined) {
        const detailUri = file.details['uri'];
        if (typeof detailUri === 'string') {
          uri = detailUri;
        }
      }
      return uri ?? '';
    } catch (error) {
      // Not a file record.
    }
    return '';
  }

  // Files another app drops. The drop lets the app read them only while it
  // lasts, so they're opened here, and copied into the app cache after.
  private receiveDrop(event: DragEvent): void {
    this.setDragHover(false);
    const uris = this.droppedUris(event);
    if (uris.length === 0) {
      event.setResult(DragResult.DRAG_FAILED);
      return;
    }
    const opened: DroppedFile[] = [];
    try {
      for (const uri of uris) {
        const file = fileIo.openSync(uri, fileIo.OpenMode.READ_ONLY);
        opened.push({ file: file, name: this.pickerDisplayName(uri) });
      }
    } catch (error) {
      this.closeDropped(opened);
      event.setResult(DragResult.DRAG_FAILED);
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'a dropped file could not be opened: %{public}d', failure.code);
      this.nativeModule?.dropFailed?.(failure.message ?? String(error));
      return;
    }
    // The files are copied, so the app they came from keeps them.
    event.dragBehavior = DragBehavior.COPY;
    event.setResult(DragResult.DRAG_SUCCESSFUL);
    this.stageDroppedFiles(opened);
  }

  // Copy the dropped files into the app cache as the picker copies several,
  // within the free space, and hand them to the shared app, which removes
  // each copy once the message no longer needs it.
  private async stageDroppedFiles(dropped: DroppedFile[]): Promise<void> {
    const staged: StagedFile[] = [];
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      let total = 0;
      for (const source of dropped) {
        total += (await fileIo.stat(source.file.fd)).size;
      }
      let remaining = await this.checkRoom(context, total, Number.MAX_SAFE_INTEGER);
      for (const source of dropped) {
        const file = await this.stageCopyOf(context, source.file.fd, source.name, remaining);
        staged.push(file);
        remaining -= file.size;
      }
      const native = this.nativeModule;
      if (native?.filesDropped === undefined) {
        this.discardStaged(staged);
        return;
      }
      hilog.info(0x0000, LOG_TAG, 'drop staged %{public}d file(s)', staged.length);
      native.filesDropped(JSON.stringify(staged));
    } catch (error) {
      this.discardStaged(staged);
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'dropped files could not be copied: %{public}s',
        failure.message ?? String(error));
      this.nativeModule?.dropFailed?.(failure.message ?? String(error));
    } finally {
      this.closeDropped(dropped);
    }
  }

  private closeDropped(dropped: DroppedFile[]): void {
    for (const source of dropped) {
      try {
        fileIo.closeSync(source.file);
      } catch (error) {
        hilog.info(0x0000, LOG_TAG, 'could not close a dropped file: %{public}d',
          (error as BusinessError).code);
      }
    }
  }

  // The native selection magnifier magnifies the XComponent where a finger
  // drags a selection in the text editor. Native passes physical window
  // pixels; the magnifier takes vp relative to the bound component.
  private applyMagnifier(visible: boolean, xPx: number, yPx: number): void {
    if (deviceInfo.sdkApiVersion < 22) {
      return;
    }
    try {
      const ui = this.getUIContext();
      const magnifier = this.magnifierInstance ?? ui.getMagnifier();
      this.magnifierInstance = magnifier;
      if (!visible) {
        if (this.magnifierBound) {
          this.magnifierBound = false;
          magnifier.unbind();
        }
        return;
      }
      if (!this.magnifierBound) {
        magnifier.bind(SURFACE_ID);
        this.magnifierBound = true;
      }
      magnifier.show(ui.px2vp(xPx), ui.px2vp(yPx));
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'magnifier failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  // The icon picker in Settings sends the icon's stable name; the system
  // wants the alternate icon name from app.json5, or an empty name for the
  // primary orange icon.
  private applyAppIcon(icon: string): void {
    this.wantedAppIcon = icon === '' || icon === 'orange' ? '' : icon;
    if (!this.switchingAppIcon) {
      this.switchAppIcon().catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG, 'app icon switch failed: %{public}s', error.message);
      });
    }
  }

  // Bring the system's icon to the one Settings chose last, one call at a
  // time, since the system may apply calls made together in either order.
  // It sets and announces an icon again even when it already shows it, as
  // the replay at every start would, so it is asked only for a different one.
  private async switchAppIcon(): Promise<void> {
    if (deviceInfo.sdkApiVersion < 26
      || typeof bundleManager.setAlternateIcon !== 'function') {
      hilog.warn(0x0000, LOG_TAG, 'alternate app icons need API 26');
      return;
    }
    this.switchingAppIcon = true;
    try {
      // Undefined when the system didn't say, so the icon is set anyway.
      let shown: string | undefined = undefined;
      try {
        const icons = await bundleManager.getAlternateIcons();
        shown = '';
        for (const info of icons) {
          if (info.enabled) {
            shown = info.iconName;
          }
        }
      } catch (error) {
        hilog.warn(0x0000, LOG_TAG, 'could not read the app icon: %{public}d',
          (error as BusinessError).code);
      }
      while (shown !== this.wantedAppIcon) {
        const wanted = this.wantedAppIcon;
        try {
          await bundleManager.setAlternateIcon(wanted);
          shown = wanted;
          hilog.info(0x0000, LOG_TAG, 'app icon set: %{public}s',
            wanted.length > 0 ? wanted : 'orange');
        } catch (error) {
          const failure = error as BusinessError;
          if (wanted.length === 0 && failure.code === 17700309) {
            // No alternate icon was enabled, so the primary one shows.
            shown = '';
          } else {
            hilog.error(0x0000, LOG_TAG, 'app icon switch failed: %{public}d %{public}s',
              failure.code, failure.message);
            if (wanted === this.wantedAppIcon) {
              return;
            }
            // Settings chose another icon meanwhile; try that one.
            shown = undefined;
          }
        }
      }
    } finally {
      this.switchingAppIcon = false;
    }
  }

  // A notification that launched the app arrives before the XComponent has
  // installed the bridge; hand it over now that the native module is ready.
  private deliverPendingNotification(): void {
    const pending = AppStorage.get<string>('flectarNotificationPayload');
    if (pending === undefined || pending.length === 0) {
      return;
    }
    const openOnly = AppStorage.get<boolean>('flectarNotificationOpenOnly') !== false;
    AppStorage.setOrCreate('flectarNotificationPayload', '');
    AppStorage.setOrCreate('flectarNotificationOpenOnly', true);
    this.nativeModule?.notificationResponse?.(pending, openOnly);
  }

  // A browser sign-in that returned while the page was still loading.
  private deliverPendingOAuthRedirect(): void {
    const pending = AppStorage.get<string>('flectarOAuthRedirect');
    if (pending === undefined || pending.length === 0) {
      return;
    }
    AppStorage.setOrCreate('flectarOAuthRedirect', '');
    this.nativeModule?.oauthRedirect?.(pending);
  }

  private reportBridgeResult(
    requestId: number, path: string, name: string, error: string = ''): boolean {
    return this.nativeModule?.submitBridgeResult?.(requestId, path, name, error) ?? false;
  }

  // The native module asks for the clipboard only when the user pastes what
  // another app copied (an in-app copy needs no read). Reading needs
  // READ_PASTEBOARD, or a physical Ctrl+V within the last two seconds, for
  // which the system allows one read. A refused read comes back empty
  // although the pasteboard holds data, and the permission is asked for then,
  // in the context of that paste.
  private async readClipboard(requestId: number): Promise<void> {
    let status = CLIPBOARD_FAILED;
    let text = '';
    let html = '';
    let imagePath = '';
    let data: pasteboard.PasteData | undefined = undefined;
    try {
      const board = pasteboard.getSystemPasteboard();
      data = await board.getData();
      const count = data.getRecordCount();
      if (count === 0 && await board.hasData()) {
        // Nothing although the clipboard holds data. Without the permission
        // the system refused the read. With it, fetching another device's
        // copy failed or ran out of time, which the next paste tries again.
        status = this.pasteboardAllowed() ? CLIPBOARD_FAILED : CLIPBOARD_REFUSED;
      } else {
        // Take the first text, HTML and picture of all records, extra
        // entries included. The records' getData fetches delayed and remote
        // entries off this thread.
        const types: Array<string> = [
          pasteboard.MIMETYPE_TEXT_PLAIN,
          pasteboard.MIMETYPE_TEXT_HTML,
          pasteboard.MIMETYPE_PIXELMAP,
        ];
        let textFailed = false;
        for (let index = 0; index < count
          && (text === '' || html === '' || imagePath === ''); index++) {
          const record: pasteboard.PasteDataRecord = data.getRecord(index);
          const valid: Array<string> = record.getValidTypes(types);
          if (text === '' && valid.includes(pasteboard.MIMETYPE_TEXT_PLAIN)) {
            const value = await this.clipboardEntry(record, pasteboard.MIMETYPE_TEXT_PLAIN);
            if (value === undefined) {
              textFailed = true;
            } else {
              text = value;
            }
          }
          if (html === '' && valid.includes(pasteboard.MIMETYPE_TEXT_HTML)) {
            const value = await this.clipboardEntry(record, pasteboard.MIMETYPE_TEXT_HTML);
            if (value !== undefined && value.length <= CLIPBOARD_HTML_LIMIT) {
              html = value;
            }
          }
          if (imagePath === '' && valid.includes(pasteboard.MIMETYPE_PIXELMAP)) {
            const imagePathValue = await this.packClipboardImage(record, requestId);
            if (imagePathValue !== undefined) {
              imagePath = imagePathValue;
            }
          }
        }
        // HTML that could not be had leaves a plain paste. Text that could
        // not be had is tried again by the next paste.
        status = textFailed && text === '' ? CLIPBOARD_FAILED : CLIPBOARD_READ;
      }
    } catch (error) {
      const failure = error as BusinessError;
      // The SDK documents 201 for a read without the permission.
      status = failure.code === 201 ? CLIPBOARD_REFUSED : CLIPBOARD_FAILED;
      hilog.error(0x0000, LOG_TAG, 'clipboard read failed: %{public}d', failure.code);
    } finally {
      if (data !== undefined) {
        try {
          // The records have been read. A copy from another device keeps the
          // pasteboard's link to that device open until the paste completes;
          // a local copy needs nothing.
          data.pasteComplete();
        } catch (error) {
          hilog.error(0x0000, LOG_TAG, 'clipboard complete failed: %{public}s',
            (error as BusinessError).message);
        }
      }
    }
    this.nativeModule?.clipboardResult?.(requestId, status, text, html, imagePath);
    if (status === CLIPBOARD_REFUSED) {
      this.askForPasteboard();
    }
  }

  // Remove staging files left by a paste that ended before the native side
  // read it, such as when the app stopped between packing and the result, and
  // photos of a QR code from a scan the app stopped in.
  private async cleanStagedPictures(): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const names = await fileIo.listFile(context.cacheDir, { recursion: false });
      for (const name of names) {
        if ((name.startsWith('clipboard-image-') && name.endsWith('.png')) ||
          name.startsWith(QR_PHOTO)) {
          await fileIo.unlink(`${context.cacheDir}/${name}`);
        }
      }
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'staged picture cleanup failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  // A picture on the clipboard, packed into the cache as PNG. The native
  // side reads it when the paste uses it and removes the staging file.
  private async packClipboardImage(
    record: pasteboard.PasteDataRecord, requestId: number): Promise<string | undefined> {
    let pixelMap: image.PixelMap | undefined = undefined;
    let packer: image.ImagePacker | undefined = undefined;
    let path = '';
    try {
      const value = await record.getData(pasteboard.MIMETYPE_PIXELMAP);
      pixelMap = value as image.PixelMap;
      const info = await pixelMap.getImageInfo();
      if (info.size.width > CLIPBOARD_IMAGE_MAX_SIDE || info.size.height > CLIPBOARD_IMAGE_MAX_SIDE) {
        hilog.error(0x0000, LOG_TAG, 'clipboard image too large');
        return undefined;
      }
      packer = image.createImagePacker();
      const png = await packer.packToData(pixelMap, { format: 'image/png', quality: 100 });
      if (png.byteLength > CLIPBOARD_IMAGE_LIMIT) {
        hilog.error(0x0000, LOG_TAG, 'clipboard image too large');
        return undefined;
      }
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      path = `${context.cacheDir}/clipboard-image-${requestId}.png`;
      const file = await fileIo.open(path,
        fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC);
      try {
        // The write can be several MiB; keep it off the UI thread.
        const written = await fileIo.write(file.fd, png);
        // A full disk cuts the write short without an error, and the
        // composer only reads a PNG's header.
        if (written !== png.byteLength) {
          throw new Error('clipboard image written only in part');
        }
      } finally {
        await fileIo.close(file);
      }
      return path;
    } catch (error) {
      if (path.length > 0) {
        fileIo.unlink(path).catch((): void => {});
      }
      hilog.error(0x0000, LOG_TAG, 'clipboard image failed: %{public}s',
        (error as BusinessError).message);
      return undefined;
    } finally {
      packer?.release();
      // Let go of the picture's pixels now rather than at garbage collection.
      pixelMap?.release();
    }
  }

  private pasteboardAllowed(): boolean {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      return abilityAccessCtrl.createAtManager().checkAccessTokenSync(
        context.applicationInfo.accessTokenId, READ_PASTEBOARD) ===
        abilityAccessCtrl.GrantStatus.PERMISSION_GRANTED;
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'clipboard access check failed: %{public}d',
        (error as BusinessError).code);
      return false;
    }
  }

  // One entry of a clipboard record as text, or undefined when it can't be
  // had: the app that copied a delayed entry renders it now, and may fail.
  private async clipboardEntry(
    record: pasteboard.PasteDataRecord, type: string): Promise<string | undefined> {
    try {
      const value: pasteboard.ValueType = await record.getData(type);
      return typeof value === 'string' ? value : '';
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'clipboard entry unavailable: %{public}d',
        (error as BusinessError).code);
      return undefined;
    }
  }

  // Ask for READ_PASTEBOARD after the system refused a paste's read, as the
  // platform guidance asks: when the user pastes, only if the clipboard holds
  // what the app can paste, and not again after a refusal. The paste is not
  // repeated, except a Paste from the input method, which is replayed once
  // access is granted.
  private async askForPasteboard(): Promise<void> {
    if (this.pasteboardAsking) {
      return;
    }
    this.pasteboardAsking = true;
    const replay = Date.now() - this.imePasteAt < IME_PASTE_WINDOW;
    try {
      const board = pasteboard.getSystemPasteboard();
      if (!board.hasDataType(pasteboard.MIMETYPE_TEXT_PLAIN) &&
        !board.hasDataType(pasteboard.MIMETYPE_TEXT_HTML) &&
        !board.hasDataType(pasteboard.MIMETYPE_PIXELMAP)) {
        return;
      }
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const manager = abilityAccessCtrl.createAtManager();
      const result: PermissionRequestResult =
        await manager.requestPermissionsFromUser(context, [READ_PASTEBOARD]);
      let granted = result.authResults.length > 0 && result.authResults[0] === 0;
      // After a refusal the system no longer shows its dialog, so offer the
      // settings dialog instead, once per launch.
      if (!granted && result.dialogShownResults !== undefined &&
        result.dialogShownResults[0] === false && !this.pasteboardSettingsOffered) {
        this.pasteboardSettingsOffered = true;
        const statuses: Array<abilityAccessCtrl.GrantStatus> =
          await manager.requestPermissionOnSetting(context, [READ_PASTEBOARD]);
        granted = statuses.length > 0 &&
          statuses[0] === abilityAccessCtrl.GrantStatus.PERMISSION_GRANTED;
      }
      if (granted && replay) {
        this.nativeModule?.imeExtendAction?.(inputMethod.ExtendAction.PASTE);
      }
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'clipboard access request failed: %{public}d',
        (error as BusinessError).code);
    } finally {
      this.pasteboardAsking = false;
    }
  }

  private openUrl(url: string): void {
    // Links come from mail content; only hand web and dialer schemes to the
    // system. Everything else (file:, app:, custom schemes) stays in-app.
    const separator = url.indexOf(':');
    const scheme = separator > 0 ? url.substring(0, separator).toLowerCase() : '';
    if (scheme !== 'http' && scheme !== 'https' && scheme !== 'mailto' && scheme !== 'tel') {
      hilog.error(0x0000, LOG_TAG, 'refusing to open a non-web address');
      return;
    }
    const abilityContext = this.getUIContext().getHostContext() as common.UIAbilityContext;
    const want: Want = {
      action: 'ohos.want.action.viewData',
      entities: ['entity.system.browsable'],
      uri: url,
    };
    abilityContext.startAbility(want)
      .then((): void => {
        hilog.info(0x0000, LOG_TAG, 'opened the sign-in page in the system browser');
      })
      .catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG, 'could not open the system browser: %{public}s', error.message);
      });
  }

  // Select one document and stage a copy in the app cache; the native side
  // only ever sees the sandbox path. An empty path means "cancelled".
  private async pickOpen(requestId: number): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const viewPicker = new picker.DocumentViewPicker(context);
      const options = new picker.DocumentSelectOptions();
      options.maxSelectNumber = 1;
      const uris = await viewPicker.select(options);
      this.nativeModule?.pickerClosed?.(requestId);
      if (uris.length === 0) {
        this.reportBridgeResult(requestId, '', '', '');
        return;
      }
      const budget = await this.checkSpace(context, uris, SINGLE_DOCUMENT_LIMIT);
      const staged = await this.stageCopy(context, uris[0], budget);
      hilog.info(0x0000, LOG_TAG, 'picker imported a document (%{public}d picked)', uris.length);
      if (!this.reportBridgeResult(requestId, staged.path, staged.name, '')) {
        // The native request timed out or was cancelled while the picker was
        // open; do not leave the staged copy behind.
        fileIo.unlink(staged.path).catch((error: BusinessError): void => {
          hilog.error(0x0000, LOG_TAG, 'could not remove the orphaned import: %{public}s',
            error.message);
        });
      }
    } catch (error) {
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'document picker failed: %{public}d %{public}s',
        failure.code, failure.message);
      this.reportBridgeResult(requestId, '', '', failure.message ?? 'document picker failed');
    }
  }

  // Scan a QR code to pair devices in Flectar Mail Sync. ScanQr uses Scan Kit
  // on HarmonyOS. On OpenHarmony it brings a photo or a picture from the
  // gallery instead, in which the native module looks for the code.
  private async scanQr(requestId: number, texts: ScanTexts): Promise<void> {
    const closed = (): void => {
      this.nativeModule?.pickerClosed?.(requestId);
    };
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const outcome = await scanWithKit(context, this.getUIContext(), texts, closed);
      closed();
      const picture = outcome.picture;
      if (picture !== undefined) {
        this.nativeModule?.findQrCode?.(requestId, picture.pixels, picture.width, picture.height);
        return;
      }
      this.reportBridgeResult(requestId, outcome.code, '', outcome.error);
    } catch (error) {
      this.nativeModule?.pickerClosed?.(requestId);
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'QR code scanner failed: %{public}d %{public}s',
        failure.code, failure.message);
      this.reportBridgeResult(requestId, '', '', failure.message ?? 'QR code scanner failed');
    }
  }

  // Select several documents and stage each copy. The native side receives a
  // JSON array only after every copy succeeds; the paths never leave the app.
  private async pickOpenMany(requestId: number, limit: number): Promise<void> {
    const staged: StagedFile[] = [];
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const viewPicker = new picker.DocumentViewPicker(context);
      const options = new picker.DocumentSelectOptions();
      options.maxSelectNumber = Math.max(1, limit);
      const uris = await viewPicker.select(options);
      this.nativeModule?.pickerClosed?.(requestId);
      if (uris.length === 0) {
        this.reportBridgeResult(requestId, '', '', '');
        return;
      }
      let remaining = await this.checkSpace(context, uris, Number.MAX_SAFE_INTEGER);
      for (const uri of uris) {
        const file = await this.stageCopy(context, uri, remaining);
        staged.push(file);
        remaining -= file.size;
      }
      const result = this.reportBridgeResult(requestId, JSON.stringify(staged), '', '');
      if (!result) {
        this.discardStaged(staged);
      }
    } catch (error) {
      this.discardStaged(staged);
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'multi-document picker failed: %{public}d %{public}s',
        failure.code, failure.message);
      this.reportBridgeResult(requestId, '', '', failure.message ?? 'document picker failed');
    }
  }

  private discardStaged(files: StagedFile[]): void {
    for (const file of files) {
      fileIo.unlink(file.path).catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG, 'could not remove the orphaned import: %{public}s',
          error.message);
      });
    }
  }

  // Ask for a destination and copy the staged file there.
  private async pickSave(requestId: number, sourcePath: string, suggestedName: string): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const viewPicker = new picker.DocumentViewPicker(context);
      const options = new picker.DocumentSaveOptions();
      options.newFileNames = [suggestedName];
      const uris = await viewPicker.save(options);
      this.nativeModule?.pickerClosed?.(requestId);
      if (uris.length === 0) {
        this.reportBridgeResult(requestId, '', '', '');
        return;
      }
      const destination = await fileIo.open(
        uris[0], fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC);
      try {
        const source = await fileIo.open(sourcePath, fileIo.OpenMode.READ_ONLY);
        try {
          await fileIo.copyFile(source.fd, destination.fd);
        } finally {
          await fileIo.close(source);
        }
      } finally {
        await fileIo.close(destination);
      }
      hilog.info(0x0000, LOG_TAG, 'picker exported a document');
      this.reportBridgeResult(requestId, uris[0], '', '');
    } catch (error) {
      const failure = error as BusinessError;
      hilog.error(0x0000, LOG_TAG, 'document save failed: %{public}d %{public}s',
        failure.code, failure.message);
      this.reportBridgeResult(requestId, '', '', failure.message ?? 'document save failed');
    }
  }

  // Slint enables the input method when an editable field gains focus. The
  // controller refuses event subscription until it is attached, so attach
  // first and register the text callbacks once it succeeds. A password field
  // changes the keyboard type, which the controller only reads at attach
  // time, so a type change detaches and attaches again. The focus event's
  // source (touch, mouse or none) travels with the request; the input method
  // decides whether to raise the soft keyboard, as it does for ArkUI's own
  // text fields.
  private showIme(password: boolean, reason: inputMethod.RequestKeyboardReason): void {
    this.imeFocused = true;
    this.imeRequestedPassword = password;
    this.imeReattachTried = false;
    try {
      if (this.imeAttachPending) {
        this.pendingImePassword = password;
        this.pendingImeReason = reason;
        return;
      }
      const controller = inputMethod.getController();
      if (this.imeAttached && this.imePassword === password) {
        controller.showTextInput(reason)
          .then((): void => {
            // updateCursor can be rejected with 12800016 until the client is
            // editable; replay the latest caret once the keyboard is shown.
            this.applyImeCursor();
          })
          .catch((error: BusinessError): void => {
            hilog.error(0x0000, LOG_TAG, 'IME show failed: %{public}d %{public}s',
              error.code, error.message);
            if (error.code === 12800009 || error.code === 12800003) {
              // The service dropped the client (detached), e.g. after the app
              // left the foreground. Clear the flag and attach again so the
              // keyboard can come up on the next focus.
              this.imeAttached = false;
              this.showIme(password, reason);
            }
          });
        return;
      }
      if (this.imeAttached) {
        this.imeAttachPending = true;
        controller.detach().then((): void => {
          this.imeAttached = false;
          this.imeAttachPending = false;
          this.imePassword = undefined;
          this.lastImeCursor = '';
          const pending = this.pendingImePassword;
          const pendingReason = this.pendingImeReason;
          this.pendingImePassword = undefined;
          this.pendingImeReason = undefined;
          if (this.imeFocused) {
            this.showIme(pending ?? password, pendingReason ?? reason);
          }
        }).catch((error: BusinessError): void => {
          this.imeAttachPending = false;
          const pending = this.pendingImePassword;
          const pendingReason = this.pendingImeReason;
          this.pendingImePassword = undefined;
          this.pendingImeReason = undefined;
          if (pending !== undefined) {
            this.showIme(pending, pendingReason ?? reason);
          }
          hilog.error(0x0000, LOG_TAG, 'IME detach failed: %{public}d %{public}s',
            error.code, error.message);
        });
        return;
      }
      this.attachIme(password, reason, true);
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'IME setup failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  // Attach the controller for a field of this type and register the text
  // callbacks once it succeeds. `reason` is the focus event's input source;
  // `showKeyboard` is true for a focus request and false for a silent reattach
  // after the window regains focus. The input method decides whether a focus
  // request raises the soft keyboard.
  private attachIme(
    password: boolean, reason: inputMethod.RequestKeyboardReason, showKeyboard: boolean): void {
    try {
      const controller = inputMethod.getController();
      const config: inputMethod.TextConfig = {
        inputAttribute: {
          textInputType: password
            ? inputMethod.TextInputType.VISIBLE_PASSWORD
            : inputMethod.TextInputType.TEXT,
          enterKeyType: password
            ? inputMethod.EnterKeyType.DONE
            : inputMethod.EnterKeyType.NEWLINE,
        },
      };
      this.imeAttachPending = true;
      const attached: Promise<void> = controller.attach(showKeyboard, config, reason);
      attached.then((): void => {
        this.imeAttached = true;
        this.imeAttachPending = false;
        this.imePassword = password;
        this.lastImeCursor = '';
        this.imeCursorRetries = 0;
        // The first cursor update usually arrives while attach() is pending;
        // replay it now that the controller accepts updateCursor().
        this.applyImeCursor();
        // (Re-)register exactly one set of handlers: a stale registration from
        // an earlier attach (or a duplicate one) would double-insert text.
        controller.off('insertText');
        controller.off('deleteLeft');
        controller.off('sendFunctionKey');
        controller.off('handleExtendAction');
        controller.on('insertText', (text: string): void => {
          this.nativeModule?.imeCommit?.(text);
        });
        controller.on('deleteLeft', (length: number): void => {
          this.nativeModule?.imeDelete?.(length);
        });
        controller.on('sendFunctionKey', (functionKey: inputMethod.FunctionKey): void => {
          this.nativeModule?.imeFunction?.(functionKey.enterKeyType);
        });
        // While the client is attached, the input method may turn
        // Ctrl+A/C/X/V into extend actions, so the XComponent never sees those
        // keys, and its soft keyboard's editing panel sends them too. The
        // native side replays the shortcut.
        controller.on('handleExtendAction', (action: inputMethod.ExtendAction): void => {
          if (action === inputMethod.ExtendAction.PASTE) {
            this.imePasteAt = Date.now();
          }
          this.nativeModule?.imeExtendAction?.(action);
        });
        hilog.info(0x0000, LOG_TAG, 'IME attached');
        const pending = this.pendingImePassword;
        const pendingReason = this.pendingImeReason;
        this.pendingImePassword = undefined;
        this.pendingImeReason = undefined;
        if (!this.imeFocused) {
          // The field lost focus while the attach was pending, when hideIme
          // had nothing to hide yet. An attached client takes input, so hide
          // it now.
          this.hideIme();
          return;
        }
        // A request that came in meanwhile is served now: a new type or a new
        // focus source needs another request, so the input method sees it, and
        // so does any request during a reattach that asked for no keyboard.
        if (pending !== undefined &&
          (pending !== password || pendingReason !== reason || !showKeyboard)) {
          this.showIme(pending, pendingReason ?? reason);
        }
      }).catch((error: BusinessError): void => {
        // A failed attach leaves the controller without its text listener,
        // so input would go nowhere: the next request attaches again.
        this.imeAttached = false;
        this.imeAttachPending = false;
        const pending = this.pendingImePassword;
        const pendingReason = this.pendingImeReason;
        this.pendingImePassword = undefined;
        this.pendingImeReason = undefined;
        if (pending !== undefined &&
          (pending !== password || pendingReason !== reason || !showKeyboard)) {
          this.showIme(pending, pendingReason ?? reason);
        }
        hilog.error(0x0000, LOG_TAG, 'IME attach failed: %{public}d %{public}s',
          error.code, error.message);
      });
    } catch (error) {
      this.imeAttachPending = false;
      hilog.error(0x0000, LOG_TAG, 'IME setup failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  // The input method service drops the client when the window loses focus,
  // which on a 2-in-1 also happens when another window is clicked. Attach
  // again when the window is focused again, without raising the keyboard, so
  // typing and the editing actions reach the focused field. A tap on the field
  // raises the keyboard as before.
  private reattachIme(): void {
    if (!this.imeFocused || this.imeAttachPending) {
      return;
    }
    this.attachIme(
      this.imeRequestedPassword, inputMethod.RequestKeyboardReason.NONE, false);
  }

  // Slint reports the caret rectangle while the field is focused. The system
  // IME uses it to place the candidate window. Remember the latest rectangle
  // even while attach() is pending; applyImeCursor() replays it afterwards.
  private imeUpdateCursor(left: number, top: number, width: number, height: number): void {
    const old = this.pendingImeCursor;
    this.pendingImeCursor = { left, top, width, height };
    if (old === undefined || old.left !== left || old.top !== top ||
      old.width !== width || old.height !== height) {
      this.imeCursorRetries = 0;
    }
    this.applyImeCursor();
  }

  private imeCursorKey(cursor: ImeCursor): string {
    return `${cursor.left},${cursor.top},${cursor.width},${cursor.height}`;
  }

  private applyImeCursor(): void {
    if (!this.imeAttached || this.pendingImeCursor === undefined) {
      return;
    }
    const cursor = this.pendingImeCursor;
    const rect = this.imeCursorKey(cursor);
    try {
      // CursorInfo is in px on the screen, while Slint reports the caret in vp
      // relative to the surface. Offset it by where the surface is on the
      // screen now, which follows window moves, maximizing and split screen.
      const ui = this.getUIContext();
      const origin = ui.getComponentUtils().getRectangleById(SURFACE_ID).screenOffset;
      const key = `${origin.x},${origin.y},${rect}`;
      if (key === this.lastImeCursor) {
        return;
      }
      const px: inputMethod.CursorInfo = {
        left: origin.x + ui.vp2px(cursor.left),
        top: origin.y + ui.vp2px(cursor.top),
        width: ui.vp2px(cursor.width),
        height: ui.vp2px(cursor.height),
      };
      inputMethod.getController().updateCursor(px).then((): void => {
        // Only remember a rectangle that is still the latest one. An older
        // request completing late must not overwrite a newer caret.
        const current = this.pendingImeCursor;
        this.imeReattachTried = false;
        if (current !== undefined && this.imeCursorKey(current) === rect) {
          this.lastImeCursor = key;
          this.imeCursorRetries = 0;
        } else {
          this.applyImeCursor();
        }
      }).catch((error: BusinessError): void => {
        // 12800009/12800003: the IME service dropped the client. Attach again
        // once, without raising the keyboard: an error that persists would
        // otherwise go back and forth between attach and updateCursor.
        if (error.code === 12800009 || error.code === 12800003) {
          hilog.info(0x0000, LOG_TAG, 'IME client detached');
          this.imeAttached = false;
          this.lastImeCursor = '';
          this.imeCursorRetries = 0;
          if (!this.imeReattachTried) {
            this.imeReattachTried = true;
            this.reattachIme();
          }
          return;
        }
        hilog.error(0x0000, LOG_TAG, 'IME cursor update failed: %{public}d', error.code);
        // 12800016 means the client is not editable yet (often while
        // showTextInput/attach is still settling). Do not mark this rectangle
        // as applied; retry the current one shortly, otherwise identical
        // updates would be deduplicated forever.
        const current = this.pendingImeCursor;
        if (current === undefined || this.imeCursorKey(current) !== rect) {
          this.applyImeCursor();
          return;
        }
        this.lastImeCursor = '';
        if (this.imeCursorRetries < 4) {
          this.imeCursorRetries += 1;
          setTimeout((): void => {
            this.applyImeCursor();
          }, 120);
        }
      });
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'IME cursor update failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  private hideIme(): void {
    this.imeFocused = false;
    // A request still waiting on an attach is for a field that has left.
    this.pendingImePassword = undefined;
    this.pendingImeReason = undefined;
    if (!this.imeAttached) {
      return;
    }
    try {
      inputMethod.getController().hideTextInput().catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG, 'IME hide failed: %{public}d', error.code);
        if (error.code === 12800009 || error.code === 12800003) {
          // Already detached on the service side; forget the local state.
          this.imeAttached = false;
        }
      });
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'IME hide failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  // Follow the app window once, so moving it re-places the IME candidate.
  private async observeWindow(): Promise<void> {
    if (this.observedWindow !== undefined) {
      return;
    }
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const appWindow = await window.getLastWindow(context);
      if (this.observedWindow !== undefined) {
        return;
      }
      this.observedWindow = appWindow;
      appWindow.on('windowRectChange', this.windowRectHandler);
      appWindow.on('windowEvent', this.windowEventHandler);
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'could not observe the window: %{public}s',
        (error as BusinessError).message);
    }
  }

  private releaseWindowObserver(): void {
    if (this.observedWindow === undefined) {
      return;
    }
    this.observedWindow.off('windowRectChange', this.windowRectHandler);
    this.observedWindow.off('windowEvent', this.windowEventHandler);
    this.observedWindow = undefined;
  }

  private applyReduceMotion(): void {
    if (this.nativeModule === undefined) {
      return;
    }
    if (deviceInfo.sdkApiVersion >= 23) {
      try {
        this.nativeModule.reduceMotion?.(accessibility.isAnimationReduceEnabledSync());
      } catch (error) {
        hilog.error(0x0000, LOG_TAG, 'could not read animation reduction: %{public}s',
          (error as BusinessError).message);
      }
    }
  }

  private applySystemColorScheme(mode: number): void {
    try {
      let colorMode = mode;
      if (colorMode < 0) {
        const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
        colorMode = context.config.colorMode ?? ConfigurationConstant.ColorMode.COLOR_MODE_NOT_SET;
      }
      if (this.nativeModule === undefined || colorMode === this.appliedColorMode) {
        return;
      }
      this.appliedColorMode = colorMode;
      this.nativeModule.setColorScheme?.(
        colorMode === ConfigurationConstant.ColorMode.COLOR_MODE_DARK);
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'could not apply the system color mode: %{public}s',
        (error as BusinessError).message);
    }
  }

  private setNotificationAvailability(state: number): void {
    this.nativeModule?.setNotificationAvailability?.(state);
  }

  // The page owns the system notification state. Rust asks through the host
  // hook once an account exists; this keeps the cache current so the request
  // is not repeated after a refusal.
  private refreshNotificationAvailability(): void {
    notificationManager.isNotificationEnabled()
      .then((enabled: boolean): void => {
        const state = enabled ? 1 : (this.notificationAsked ? 2 : 0);
        if (state !== this.lastNotificationState) {
          this.lastNotificationState = state;
          hilog.info(0x0000, LOG_TAG,
            'notification availability: enabled=%{public}d asked=%{public}d state=%{public}d',
            enabled ? 1 : 0, this.notificationAsked ? 1 : 0, state);
        }
        this.setNotificationAvailability(state);
        if (enabled && this.notificationPollTimer !== undefined) {
          clearInterval(this.notificationPollTimer);
          this.notificationPollTimer = undefined;
        }
      })
      .catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG,
          'isNotificationEnabled failed: %{public}d %{public}s', error.code, error.message);
        this.setNotificationAvailability(0);
      });
  }

  // The legacy settings page resolves when it opens, not when it closes. Poll
  // briefly so enabling notifications there still clears the blocked banner
  // without restarting the app. The timer stops as soon as notifications are
  // allowed, or after two minutes.
  private startNotificationPoll(): void {
    if (this.notificationPollTimer !== undefined) {
      clearInterval(this.notificationPollTimer);
    }
    let attempts = 0;
    this.notificationPollTimer = setInterval((): void => {
      attempts += 1;
      this.refreshNotificationAvailability();
      if (attempts >= 120 && this.notificationPollTimer !== undefined) {
        clearInterval(this.notificationPollTimer);
        this.notificationPollTimer = undefined;
      }
    }, 1000);
  }

  private async persistNotificationAsked(asked: boolean): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const store = await preferences.getPreferences(context, PRIVACY_STORE);
      await store.put(NOTIFICATION_ASKED_KEY, asked);
      await store.flush();
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'notification state could not be stored: %{public}s',
        (error as BusinessError).message);
    }
  }

  // Rust calls this when the accounts change, starting with the first one. A
  // refusal must not bring the prompt back, so the page records that it asked;
  // only a failure to show the dialog leaves a retry open.
  private requestNotificationPermission(): void {
    if (this.notificationAsked) {
      this.refreshNotificationAvailability();
      return;
    }
    this.notificationAsked = true;
    this.persistNotificationAsked(true);
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      notificationManager.isNotificationEnabled()
        .then((enabled: boolean): void => {
          if (enabled) {
            this.setNotificationAvailability(1);
            return;
          }
          notificationManager.requestEnableNotification(context)
            .then((): void => {
              this.setNotificationAvailability(1);
              hilog.info(0x0000, LOG_TAG, 'notification permission granted');
            })
            .catch((error: BusinessError): void => {
              if (error.code === 1600004) {
                this.setNotificationAvailability(2);
              } else {
                this.notificationAsked = false;
                this.persistNotificationAsked(false);
                this.setNotificationAvailability(0);
              }
              hilog.error(0x0000, LOG_TAG,
                'notification permission not granted: %{public}d %{public}s',
                error.code, error.message);
            });
        })
        .catch((error: BusinessError): void => {
          this.notificationAsked = false;
          this.persistNotificationAsked(false);
          this.setNotificationAvailability(0);
          hilog.error(0x0000, LOG_TAG,
            'isNotificationEnabled failed: %{public}d %{public}s', error.code, error.message);
        });
    } catch (error) {
      this.notificationAsked = false;
      this.persistNotificationAsked(false);
      this.setNotificationAvailability(0);
      hilog.error(0x0000, LOG_TAG, 'notification permission request failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  // Open this app's system notification settings, where a user who refused
  // the one-time prompt can turn notifications back on. On API 26 the promise
  // settles when the semi-modal closes; older versions settle when the page
  // connects, so the short poll picks up the change after it closes.
  private openNotificationSettings(): void {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      if (deviceInfo.sdkApiVersion >= 26) {
        notificationManager.openNotificationSettingsWithResult(context)
          .then((): void => {
            this.refreshNotificationAvailability();
          })
          .catch((error: BusinessError): void => {
            hilog.error(0x0000, LOG_TAG,
              'open notification settings with result failed: %{public}d %{public}s',
              error.code, error.message);
            this.refreshNotificationAvailability();
          });
      } else {
        this.openNotificationSettingsLegacy(context);
      }
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'open notification settings failed: %{public}s',
        (error as BusinessError).message);
    }
  }

  private openNotificationSettingsLegacy(context: common.UIAbilityContext): void {
    notificationManager.openNotificationSettings(context)
      .then((): void => {
        this.refreshNotificationAvailability();
        this.startNotificationPoll();
      })
      .catch((error: BusinessError): void => {
        hilog.error(0x0000, LOG_TAG,
          'open notification settings failed: %{public}d %{public}s',
          error.code, error.message);
      });
  }

  // Keep ArkTS resource loading aligned with the Slint language setting. The
  // system applies a chosen language at once, and 'default', which follows
  // the system language, from the next cold start.
  private updateAppPreferredLanguage(language: string): void {
    try {
      i18n.System.setAppPreferredLanguage(language);
      hilog.info(0x0000, LOG_TAG, 'app preferred language set: %{public}s', language);
    } catch (error) {
      hilog.error(0x0000, LOG_TAG, 'could not set app preferred language: %{public}s',
        (error as BusinessError).message);
    }
  }

  // Publish one notification through the shared ArkTS publisher.
  private async notify(json: string): Promise<void> {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
    await publishNotification(
      context, context.abilityInfo.bundleName, context.abilityInfo.name, json);
  }

  private withdrawNotifications(idsJson: string): void {
    withdrawNotifications(idsJson);
  }

  private setBadge(count: number): void {
    setBadge(count);
  }

  // Start or stop the deferred task the host runs for new mail. The system
  // decides the exact time; the request asks for a check about every twenty
  // minutes, persisted across restarts, on any network.
  private checksWanted(wanted: boolean): void {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      const work: workScheduler.WorkInfo = {
        workId: 1001,
        bundleName: context.abilityInfo.bundleName,
        abilityName: 'WorkSchedulerAbility',
        isPersisted: true,
        isRepeat: true,
        repeatCycleTime: 20 * 60 * 1000,
        networkType: workScheduler.NetworkType.NETWORK_TYPE_ANY,
      };
      if (wanted) {
        workScheduler.startWork(work);
        hilog.info(0x0000, LOG_TAG, 'background check scheduled');
      } else {
        workScheduler.stopWork(work, true);
        hilog.info(0x0000, LOG_TAG, 'background check stopped');
      }
    } catch (error) {
      const failure = error as BusinessError;
      if (failure.message.includes('already added')) {
        hilog.info(0x0000, LOG_TAG, 'background check already scheduled');
      } else {
        hilog.error(0x0000, LOG_TAG, 'background check scheduling failed: %{public}s',
          failure.message);
      }
    }
  }

  // Copy a picked (URI-granted) file into the app cache so native code never
  // touches provider URIs.
  /**
   * @throws { BusinessError } when the picked file cannot be opened or copied;
   * the caller reports it through the bridge result.
   */
  private pickerDisplayName(uri: string): string {
    try {
      const name = new fileUri.FileUri(uri).name;
      if (name.length > 0) {
        return name;
      }
    } catch (error) {
      // Fall back to the raw URI basename below on older providers.
    }
    let raw = uri.split('/').pop() ?? '';
    const query = raw.search(/[?#]/);
    if (query >= 0) {
      raw = raw.substring(0, query);
    }
    try {
      raw = decodeURIComponent(raw);
    } catch (error) {
      // Keep the encoded name rather than failing the attachment import.
    }
    return raw;
  }

  // Check the picked documents' reported sizes before anything is copied:
  // their total against `maxBytes`, and against the free space, which a copy
  // never takes below the reserve. Returns the most the actual copy may take,
  // since a provider can report less than it streams.
  private async checkSpace(
    context: common.UIAbilityContext, uris: string[], maxBytes: number): Promise<number> {
    let total = 0;
    for (const uri of uris) {
      const file = await fileIo.open(uri, fileIo.OpenMode.READ_ONLY);
      try {
        total += (await fileIo.stat(file.fd)).size;
      } finally {
        await fileIo.close(file);
      }
    }
    return this.checkRoom(context, total, maxBytes);
  }

  // `total` bytes against `maxBytes` and the free space, as `checkSpace`
  // checks them.
  private async checkRoom(
    context: common.UIAbilityContext, total: number, maxBytes: number): Promise<number> {
    if (total > maxBytes) {
      throw new Error('File exceeds the transfer limit.');
    }
    const free = await statfs.getFreeSize(context.cacheDir);
    if (total + FREE_SPACE_RESERVE > free) {
      throw new Error('There is not enough free space on this device.');
    }
    return Math.min(maxBytes, Math.max(0, free - FREE_SPACE_RESERVE));
  }

  private async stageCopy(
    context: common.UIAbilityContext, uri: string, maxBytes: number): Promise<StagedFile> {
    const source = await fileIo.open(uri, fileIo.OpenMode.READ_ONLY);
    try {
      // FileUri.name returns the decoded name, with a basename fallback for
      // older providers.
      return await this.stageCopyOf(context, source.fd, this.pickerDisplayName(uri), maxBytes);
    } finally {
      await fileIo.close(source);
    }
  }

  // Copy an open file into the app cache, for a picked or dropped document
  // named `name`.
  private async stageCopyOf(
    context: common.UIAbilityContext, fd: number, name: string, maxBytes: number): Promise<StagedFile> {
    const directory = `${context.cacheDir}/imports`;
    try {
      await fileIo.mkdir(directory, true);
    } catch (error) {
      // OHOS's mkdir reports 13900015 when the directory already exists (the
      // previous import leaves it behind), unlike Node's recursive mkdir. That
      // is harmless; a genuinely unusable directory surfaces in the copy below.
      const failure = error as BusinessError;
      hilog.info(0x0000, LOG_TAG, 'stage: mkdir reported %{public}d; continuing', failure.code);
    }
    // Never reuse the document's name (or a predictable timestamp) in the
    // cache: it can leak the user's document name and collide with another
    // staged import. Keep only a short extension for content detection. The
    // display name is a separate field.
    const dot = name.lastIndexOf('.');
    const extension = dot > 0
      ? name.substring(dot).replace(/[^A-Za-z0-9.]/g, '').substring(0, 12)
      : '';
    const destination = `${directory}/import-${util.generateRandomUUID(true)}${extension}`;
    try {
      const size = await copyFileBounded(fd, destination, maxBytes);
      return { path: destination, name: name, size: size };
    } catch (error) {
      await fileIo.unlink(destination).catch((unlinkError: BusinessError): void => {
        hilog.info(0x0000, LOG_TAG, 'could not remove partial import: %{public}s',
          unlinkError.message ?? String(unlinkError));
      });
      throw new Error((error as BusinessError).message ?? String(error));
    }
  }
}
