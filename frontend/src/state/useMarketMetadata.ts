import { useEffect, useState } from "react";
import { getDisplayFxRates, getFactors } from "../api";
import { retryBootGet } from "../boot";
import type { DisplayFxRatesResponse, FactorMetadataMap } from "../types";

/** Each optional feed settles independently. A late response must not replace a newer boot. */
export function useMarketMetadata(bootSerial: number) {
  const [factorMeta, setFactorMeta] = useState<FactorMetadataMap>({});
  const [fxRates, setFxRates] = useState<DisplayFxRatesResponse | null>(null);
  useEffect(() => {
    let active = true;
    void retryBootGet(getFactors).catch(() => []).then(data => {
      if (active) {
        const next: FactorMetadataMap = {};
        for (const item of data) next[item.key] = item;
        setFactorMeta(next);
      }
    });
    void getDisplayFxRates().catch(() => null).then(data => {
      if (active) setFxRates(data);
    });
    return () => { active = false; };
  }, [bootSerial]);
  return { factorMeta, fxRates };
}
