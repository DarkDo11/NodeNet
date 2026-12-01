const time = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });
const week = new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "short", hour: "2-digit" });
const month = new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "short" });
const year = new Intl.DateTimeFormat(undefined, { month: "short", year: "numeric" });
const timestamp = new Intl.DateTimeFormat(undefined, {
  year: "numeric", month: "short", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit",
});

export const formatDateTime = (value: string | number) => {
  const date = new Date(value);
  return Number.isFinite(date.getTime()) ? timestamp.format(date) : "--";
};

export const formatChartTick = (value: number, range: string) => {
  if (!Number.isFinite(value)) return "--";
  return (range === "1d" ? time : range === "1w" ? week : range === "1m" ? month : year).format(value);
};
