import { common } from '@kit.AbilityKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { camera, cameraPicker } from '@kit.CameraKit';
import { fileIo, fileUri, picker } from '@kit.CoreFileKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { util } from '@kit.ArkTS';
import { UIContext } from '@kit.ArkUI';

const LOG_TAG = 'FlectarOhos';
const CACHE_PREFIX = 'qr-scan-';
const IMAGE_FILTERS = ['Images (.png, .jpg, .webp, .bmp, .gif)|.png,.jpg,.jpeg,.webp,.bmp,.gif'];

export interface ScanOutcome {
  code: string;
  error: string;
}

function emptyOutcome(): ScanOutcome {
  return { code: '', error: '' };
}

async function removeStaged(path: string): Promise<void> {
  try {
    await fileIo.unlink(path);
  } catch (error) {
    const failure = error as BusinessError;
    hilog.info(0x0000, LOG_TAG, 'could not remove QR image: %{public}s',
      failure.message ?? String(error));
  }
}

function decodeStaged(path: string, decodeImage: (path: string) => string): ScanOutcome {
  const text = decodeImage(path);
  if (text.length === 0) {
    return { code: '', error: 'No QR code was found in the image.' };
  }
  return { code: text, error: '' };
}

// Prefer the back camera on phones and tablets; a 2in1 with only a webcam
// uses its front camera.
function preferredCameraPosition(context: common.UIAbilityContext): camera.CameraPosition {
  try {
    const devices = camera.getCameraManager(context).getSupportedCameras();
    for (const device of devices) {
      if (device.cameraPosition === camera.CameraPosition.CAMERA_POSITION_BACK) {
        return camera.CameraPosition.CAMERA_POSITION_BACK;
      }
    }
    for (const device of devices) {
      if (device.cameraPosition === camera.CameraPosition.CAMERA_POSITION_FRONT) {
        return camera.CameraPosition.CAMERA_POSITION_FRONT;
      }
    }
    if (devices.length > 0) {
      return devices[0].cameraPosition;
    }
  } catch (error) {
    const failure = error as BusinessError;
    hilog.info(0x0000, LOG_TAG, 'camera probe failed: %{public}s',
      failure.message ?? String(error));
  }
  return camera.CameraPosition.CAMERA_POSITION_BACK;
}

// Take a photo with Camera Kit's system camera picker. It handles camera
// permission itself, and saves the JPEG in the app cache so no media-library
// copy is left behind.
async function scanPhoto(
  context: common.UIAbilityContext,
  decodeImage: (path: string) => string,
): Promise<ScanOutcome> {
  const path = `${context.cacheDir}/${CACHE_PREFIX}camera-${util.generateRandomUUID(true)}.jpg`;
  const created = await fileIo.open(
    path, fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.CREATE | fileIo.OpenMode.TRUNC);
  await fileIo.close(created);
  try {
    const result = await cameraPicker.pick(
      context,
      [cameraPicker.PickerMediaType.PHOTO],
      {
        cameraPosition: preferredCameraPosition(context),
        saveUri: fileUri.getUriFromPath(path),
      });
    if (result.resultCode !== 0 || result.resultUri.length === 0) {
      hilog.info(0x0000, LOG_TAG, 'camera picker ended without a photo (%{public}d)',
        result.resultCode);
      return emptyOutcome();
    }
    hilog.info(0x0000, LOG_TAG, 'camera picker returned a photo');
    return decodeStaged(path, decodeImage);
  } finally {
    await removeStaged(path);
  }
}

// Also scan a QR code from an image already on the device, like Scan Kit's
// album button on HarmonyOS.
async function scanImage(
  context: common.UIAbilityContext,
  decodeImage: (path: string) => string,
): Promise<ScanOutcome> {
  try {
    const viewPicker = new picker.DocumentViewPicker(context);
    const options = new picker.DocumentSelectOptions();
    options.maxSelectNumber = 1;
    options.fileSuffixFilters = IMAGE_FILTERS;
    const uris = await viewPicker.select(options);
    if (uris.length === 0) {
      return emptyOutcome();
    }
    const path = `${context.cacheDir}/${CACHE_PREFIX}picked-${util.generateRandomUUID(true)}`;
    const source = await fileIo.open(uris[0], fileIo.OpenMode.READ_ONLY);
    try {
      const target = await fileIo.open(
        path, fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.CREATE | fileIo.OpenMode.TRUNC);
      try {
        await fileIo.copyFile(source.fd, target.fd);
      } finally {
        await fileIo.close(target);
      }
    } finally {
      await fileIo.close(source);
    }
    try {
      hilog.info(0x0000, LOG_TAG, 'QR image picked');
      return decodeStaged(path, decodeImage);
    } finally {
      await removeStaged(path);
    }
  } catch (error) {
    const failure = error as BusinessError;
    hilog.error(0x0000, LOG_TAG, 'QR image picker failed: %{public}d %{public}s',
      failure.code, failure.message);
    return { code: '', error: failure.message ?? 'QR image picker failed' };
  }
}

export async function scanQr(
  context: common.UIAbilityContext,
  uiContext?: UIContext,
  decodeImage?: (path: string) => string,
): Promise<ScanOutcome> {
  if (uiContext === undefined || decodeImage === undefined) {
    return { code: '', error: 'The QR code scanner is not available.' };
  }
  let mode = -1;
  try {
    const choice = await uiContext.getPromptAction().showActionMenu({
      title: 'Scan QR code',
      buttons: [
        { text: 'Take photo', color: '#0a59f7' },
        { text: 'Choose image', color: '#182431' },
      ],
    });
    mode = choice.index;
  } catch (error) {
    const failure = error as BusinessError;
    hilog.info(0x0000, LOG_TAG, 'QR scan menu closed: %{public}s',
      failure.message ?? String(error));
    return emptyOutcome();
  }
  try {
    if (mode === 0) {
      return await scanPhoto(context, decodeImage);
    }
    if (mode === 1) {
      return await scanImage(context, decodeImage);
    }
    return emptyOutcome();
  } catch (error) {
    const failure = error as BusinessError;
    hilog.error(0x0000, LOG_TAG, 'QR code scanner failed: %{public}d %{public}s',
      failure.code, failure.message);
    return { code: '', error: failure.message ?? 'QR code scanner failed' };
  }
}
