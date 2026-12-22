function scaled(value: number, units: string[]) {
  let size = value;
  let unit = 0;
  while (size >= 1000 && unit < units.length - 1) {
    size /= 1000;
    unit += 1;
  }
  const short = size >= 10 || unit === 0 ? Math.round(size) : size.toFixed(1);
  return `${short} ${units[unit]}`;
}

export const bytes = (value: number) =>
  scaled(value, ["B", "KB", "MB", "GB", "TB"]);

/** Takes bytes per second. Internet connections are sold in bits. */
export const bitRate = (value: number) =>
  scaled(value * 8, ["bit/s", "kbit/s", "Mbit/s", "Gbit/s"]);

export const percent = (value: number) => `${Math.round(value * 100)}%`;

export function duration(seconds: number) {
  if (seconds < 3600) return `${Math.floor(seconds / 60)} min`;
  if (seconds < 172_800) return `${Math.floor(seconds / 3600)} h`;
  return `${Math.floor(seconds / 86_400)} days`;
}
