export type Sortable = string | number | undefined;

/** Items without a value come last, in both directions. The rest keeps its order. */
export function sorted<T>(
  items: T[],
  value: (item: T) => Sortable,
  descending: boolean,
) {
  return items
    .map((item) => ({ item, value: value(item) }))
    .sort((a, b) => {
      const known = (v: Sortable) => v !== undefined && v !== "";
      if (!known(a.value) || !known(b.value))
        return Number(known(b.value)) - Number(known(a.value));
      const difference =
        typeof a.value === "number" && typeof b.value === "number"
          ? a.value - b.value
          : String(a.value).localeCompare(String(b.value), undefined, {
              numeric: true,
            });
      return descending ? -difference : difference;
    })
    .map(({ item }) => item);
}
