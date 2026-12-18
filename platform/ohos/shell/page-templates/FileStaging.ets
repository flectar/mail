import { fileIo } from '@kit.CoreFileKit';

// Copy `sourceFd` into a newly created `destinationPath`, stopping as soon
// as more than `maxBytes` arrive. Provider URIs can report a small size and
// still stream more, so the cap is enforced on the bytes actually copied.
export async function copyFileBounded(
  sourceFd: number, destinationPath: string, maxBytes: number): Promise<number> {
  const target = await fileIo.open(
    destinationPath,
    fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.CREATE | fileIo.OpenMode.TRUNC);
  try {
    const chunk = new ArrayBuffer(256 * 1024);
    let total = 0;
    while (true) {
      const read = await fileIo.read(sourceFd, chunk);
      if (read <= 0) {
        return total;
      }
      if (total + read > maxBytes) {
        throw new Error('File exceeds the transfer limit.');
      }
      let written = 0;
      while (written < read) {
        const remaining = read - written;
        const buffer = written === 0 ? chunk : chunk.slice(written, read);
        const count = await fileIo.write(target.fd, buffer, { length: remaining });
        if (count <= 0) {
          throw new Error('Could not write the copied file.');
        }
        written += count;
      }
      total += read;
    }
  } finally {
    await fileIo.close(target);
  }
}
