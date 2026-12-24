function scaled(value: number, units: string[]) {
  let size = value;
  let unit = 0;
  while (size >= 1000 && unit < units.length - 1) {
    size /= 1000;
    unit += 1;
  }
  const short =
    size >= 10 || unit === 0 ? Math.round(size) : Number(size.toFixed(1));
  return `${short} ${units[unit]}`;
}

export const bytes = (value: number) =>
  scaled(value, ["B", "KB", "MB", "GB", "TB"]);

/** Takes bytes per second. Internet connections are sold in bits. */
export const bitRate = (value: number) =>
  scaled(value * 8, ["bit/s", "kbit/s", "Mbit/s", "Gbit/s"]);

/** Whether it is a part of a MAC address, with any separators or none. */
export function inMac(mac: string, text: string) {
  const digits = (value: string) => value.replace(/[\s:.-]/g, "").toLowerCase();
  const part = digits(text);
  // Less is more likely a part of a name or an IP address.
  return /^[0-9a-f]{4,12}$/.test(part) && digits(mac).includes(part);
}

/** Traffic both ways. A line may only end between the two. */
export const downUp = (down: string, up: string) =>
  [`↓ ${down}`, `↑ ${up}`].map((t) => t.replaceAll(" ", "\u00a0")).join(" ");

/** Small ones get a decimal place, because 0.4% of something lost is not none. */
export const percent = (value: number) => {
  const hundredths = value * 100;
  const isSmall = hundredths > 0 && hundredths < 9.95;
  return `${isSmall ? Number(hundredths.toFixed(1)) : Math.round(hundredths)}%`;
};

/** Never says 100% if there was an outage. */
export const availability = (share: number) =>
  `${Math.floor(share * 10_000) / 100}%`;

export const dbm = (value: number) => `${Math.round(value)} dBm`;

export const milliseconds = (seconds: number) => {
  const ms = seconds * 1000;
  return `${ms < 10 ? Number(ms.toFixed(1)) : Math.round(ms)} ms`;
};

export function duration(seconds: number) {
  if (seconds < 3600) return `${Math.floor(seconds / 60)} min`;
  if (seconds < 172_800) return `${Math.floor(seconds / 3600)} h`;
  return `${Math.floor(seconds / 86_400)} days`;
}

export function ago(seconds: number) {
  if (seconds < 120) return "less than 2 minutes ago";
  if (seconds < 7200) return `${Math.floor(seconds / 60)} minutes ago`;
  if (seconds < 172_800) return `${Math.floor(seconds / 3600)} hours ago`;
  return `${Math.floor(seconds / 86_400)} days ago`;
}

export function band(mhz: number) {
  if (mhz < 3000) return "2.4 GHz";
  return mhz < 5925 ? "5 GHz" : "6 GHz";
}

/** The number of the channel at this frequency. */
export function channelOf(mhz: number) {
  if (mhz === 2484) return 14;
  if (mhz < 3000) return (mhz - 2407) / 5;
  if (mhz < 5925) return (mhz - 5000) / 5;
  return mhz === 5935 ? 2 : (mhz - 5950) / 5;
}

export const linkSpeed = (mbits: number) =>
  mbits >= 1000 ? `${mbits / 1000} Gbit/s` : `${mbits} Mbit/s`;

/** Of Unix time. */
export const day = (seconds: bigint) =>
  new Date(Number(seconds) * 1000).toLocaleDateString([], {
    dateStyle: "medium",
  });

const isThisYear = (date: Date) =>
  date.getFullYear() === new Date().getFullYear();

/** Unix time. Only says the year if it is another one. */
export function dateTime(seconds: number | bigint) {
  const date = new Date(Number(seconds) * 1000);
  return date.toLocaleString([], {
    year: isThisYear(date) ? undefined : "numeric",
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

export const time = (seconds: number | bigint) =>
  new Date(Number(seconds) * 1000).toLocaleTimeString([], {
    hour: "numeric",
    minute: "2-digit",
  });

/** To put above what happened on that day. */
export function dayTitle(seconds: number | bigint) {
  const date = new Date(Number(seconds) * 1000);
  const yesterday = new Date();
  if (date.toDateString() === yesterday.toDateString()) return "Today";
  yesterday.setDate(yesterday.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString()) return "Yesterday";
  return date.toLocaleDateString([], {
    weekday: "long",
    year: isThisYear(date) ? undefined : "numeric",
    month: "long",
    day: "numeric",
  });
}
