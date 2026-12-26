import { common } from '@kit.AbilityKit';
import { UIContext } from '@kit.ArkUI';
import { util } from '@kit.ArkTS';
import { BusinessError } from '@kit.BasicServicesKit';
import { camera, cameraPicker } from '@kit.CameraKit';
import { fileIo, fileUri } from '@kit.CoreFileKit';
import { image } from '@kit.ImageKit';
import { photoAccessHelper } from '@kit.MediaLibraryKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { QR_PHOTO, ScanOutcome, ScanPicture, ScanTexts } from '../common/QrScan';

const LOG_TAG = 'FlectarOhos';
// The longest side of the picture the code is looked for in; `LONGEST_SIDE`
// in qr.rs refuses larger ones.
const LONGEST_SIDE = 3200;
// A picture of more pixels isn't opened. Some formats can only be decoded at
// full size, which takes four bytes for each.
const MOST_PIXELS = 100 * 1000 * 1000;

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

// Decode the picture at `uri` with Image Kit, which does the work off the UI
// thread, no larger than the search needs. A picture that can't be decoded
// comes back empty, and the search then finds no code in it. One that can't be
// opened says nothing about codes, so that error goes to the caller.
async function decode(uri: string): Promise<ScanPicture> {
  const file = await fileIo.open(uri, fileIo.OpenMode.READ_ONLY);
  let source: image.ImageSource | undefined = undefined;
  let pixelMap: image.PixelMap | undefined = undefined;
  try {
    source = image.createImageSource(file.fd);
    const full = (await source.getImageInfo()).size;
    if (full.width * full.height > MOST_PIXELS) {
      throw new Error(`${full.width} by ${full.height} pixels are too many`);
    }
    const scale = Math.min(1, LONGEST_SIDE / Math.max(full.width, full.height));
    pixelMap = await source.createPixelMap({
      desiredSize: {
        width: Math.max(1, Math.round(full.width * scale)),
        height: Math.max(1, Math.round(full.height * scale)),
      },
      desiredPixelFormat: image.PixelMapFormat.RGBA_8888,
    });
    const size = (await pixelMap.getImageInfo()).size;
    const pixels = new ArrayBuffer(pixelMap.getPixelBytesNumber());
    await pixelMap.readPixelsToBuffer(pixels);
    return { pixels: pixels, width: size.width, height: size.height };
  } catch (error) {
    const failure = error as BusinessError;
    hilog.error(0x0000, LOG_TAG, 'QR picture not decoded: %{public}s',
      failure.message ?? String(error));
    return { pixels: new ArrayBuffer(0), width: 0, height: 0 };
  } finally {
    // Let go of the picture now rather than at garbage collection.
    pixelMap?.release().catch((): void => {});
    source?.release().catch((): void => {});
    fileIo.close(file).catch((): void => {});
  }
}

// Take a photo with the system's camera, which needs no camera permission of
// the app. It writes to a file that exists already, here in the app's cache,
// so the photo doesn't land in the gallery.
async function scanPhoto(
  context: common.UIAbilityContext, closed: () => void): Promise<ScanOutcome> {
  // Index.ets removes photos of this name that a stopped app left behind.
  const path = `${context.cacheDir}/${QR_PHOTO}${util.generateRandomUUID(true)}.jpg`;
  const uri = fileUri.getUriFromPath(path);
  try {
    await fileIo.close(await fileIo.open(
      path, fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.CREATE | fileIo.OpenMode.TRUNC));
    const result = await cameraPicker.pick(
      context,
      [cameraPicker.PickerMediaType.PHOTO],
      { cameraPosition: preferredCameraPosition(context), saveUri: uri });
    closed();
    if (result.resultCode !== 0 || result.resultUri.length === 0) {
      hilog.info(0x0000, LOG_TAG, 'camera closed without a photo (%{public}d)',
        result.resultCode);
      return { code: '', error: '' };
    }
    return { code: '', error: '', picture: await decode(uri) };
  } finally {
    await fileIo.unlink(path).catch((error: BusinessError): void => {
      hilog.error(0x0000, LOG_TAG, 'could not remove the QR photo: %{public}s', error.message);
    });
  }
}

// Choose a picture from the system's gallery, which gives the app that one to
// read, without a permission. The gallery offers those with QR codes first.
async function scanPicture(closed: () => void): Promise<ScanOutcome> {
  const options = new photoAccessHelper.PhotoSelectOptions();
  options.MIMEType = photoAccessHelper.PhotoViewMIMETypes.IMAGE_TYPE;
  options.maxSelectNumber = 1;
  // The menu has the camera, whose photo stays out of the gallery.
  options.isPhotoTakingSupported = false;
  options.isEditSupported = false;
  options.recommendationOptions = {
    recommendationType: photoAccessHelper.RecommendationType.QR_CODE,
  };
  const result = await new photoAccessHelper.PhotoViewPicker().select(options);
  closed();
  if (result.photoUris.length === 0) {
    return { code: '', error: '' };
  }
  return { code: '', error: '', picture: await decode(result.photoUris[0]) };
}

// Scan a QR code in a photo taken now or a picture from the gallery.
// `closed` is called once the system's window has closed.
export async function scanQr(
  context: common.UIAbilityContext,
  uiContext: UIContext,
  texts: ScanTexts,
  closed: () => void,
): Promise<ScanOutcome> {
  let choice = -1;
  try {
    const color = $r('sys.color.ohos_id_color_text_primary');
    const menu = await uiContext.getPromptAction().showActionMenu({
      title: texts.title,
      buttons: [
        { text: texts.photo, color: color },
        { text: texts.picture, color: color },
      ],
    });
    choice = menu.index;
  } catch (error) {
    // Closing the menu ends here as well, with this message.
    if ((error as BusinessError).message !== 'cancel') {
      throw error as Error;
    }
  }
  if (choice === 0) {
    return scanPhoto(context, closed);
  }
  if (choice === 1) {
    return scanPicture(closed);
  }
  return { code: '', error: '' };
}
