// What the page and the scanner module of each flavour (ScanQr.ets) share.

// The words on a scanner the app draws itself, in the app's language.
export interface ScanTexts {
  title: string;
  photo: string;
  picture: string;
}

// A decoded picture, four bytes for each pixel.
export interface ScanPicture {
  pixels: ArrayBuffer;
  width: number;
  height: number;
}

// Without a code, an error or a picture the person closed the scanner.
export interface ScanOutcome {
  code: string;
  error: string;
  // The native module looks for the code in it.
  picture?: ScanPicture;
}

// The name of a photo in the cache begins with this.
export const QR_PHOTO = 'qr-photo-';
