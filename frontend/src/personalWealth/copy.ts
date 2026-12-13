import type { SupportedLanguage } from "../types";

const JA: Record<string, string> = {
  "Household Wealth Planning": "家計資産プランニング",
  "Admin-only personal financial planning workspace. Educational/research modeling only — not investment, tax, or legal advice.":
    "管理者専用の個人資産設計ワークスペースです。教育・検証目的の試算であり、投資・税務・法務の助言ではありません。",
  Overview: "概要",
  "Balance Sheet": "貸借対照表",
  "Cash Flow": "キャッシュフロー",
  Goals: "目標・資金配分",
  Projections: "長期シミュレーション",
  Stress: "家計ストレス・配分",
  "Reporting currency": "表示通貨",
  "As-of date": "基準日",
  "Entity view": "集計範囲",
  "Household only": "家計のみ",
  "Business only": "事業のみ",
  Combined: "合算",
  "Plan version": "プラン",
  Refresh: "更新",
  Export: "出力",
  "Open Book": "保有銘柄へ",
  "Open Optimize": "最適化へ",
  "Open VaR": "VaRへ",
  "Open Library": "ライブラリへ",
  "What changed in net worth?": "純資産はどう変化したか",
  "What cash is available after commitments?": "制約後に使える現金はいくらか",
  "Which goal needs attention first?": "最初に手当てすべき目標は何か",
  "Net worth": "純資産",
  "Gross assets": "総資産",
  Liabilities: "負債",
  "Free cash (base currency)": "利用可能現金（基準通貨）",
  "All-currency spot free cash": "全通貨スポット換算（為替コスト前）",
  "Protected reserves": "保護リザーブ",
  "Card obligations set aside": "カード支払引当",
  "Income-stop runway": "収入停止時の耐久月数",
  "Priority issue": "最優先の確認項目",
  "Drill down": "詳細を見る",
  "No critical issues detected": "緊急の課題は検出されていません",
  "First-run setup": "初回セットアップ",
  "Link existing admin portfolios or import a statement CSV/JSON without creating a portfolio first.":
    "既存の管理者ポートフォリオを連携するか、明細CSV/JSONを取り込んで家計全体を一元管理できます。",
  "Import statement": "明細を取り込む",
  "Add account": "口座・資産を追加",
  "Link portfolios": "ポートフォリオ連携",
  "Net-worth history & change waterfall": "純資産推移と増減要因分解",
  "Liquidity by currency": "通貨別の流動性内訳",
  "Deterministic insights ($0 AI)": "決定論的インサイト（AI課金ゼロ）",
  "Accounts, assets & liabilities": "口座・資産・負債一覧",
  "Name": "名称",
  "Kind": "種別",
  "Currency": "通貨",
  "Amount / Value": "金額・評価額",
  "Units": "数量",
  "Unit price": "単価",
  "Ticker": "ティッカー",
  "Liquidity": "流動性",
  "Save account": "口座を保存",
  "Import & Reconcile": "取込と照合（プレビュー必須）",
  "Source": "取込元",
  "Data shape": "データ形式",
  "Paste CSV, TSV, or JSON statement": "CSV・TSV・JSON明細を貼り付け",
  "Preview import": "差分プレビュー",
  "Confirm & apply preview": "確認して反映",
  "Revert last import": "直前の取込を取消",
  "Allow removals (separate confirmation)": "削除を許可（別途確認）",
  "Transparency & audit": "集計の透明性と照合チェック",
  "Inclusions": "集計対象",
  "Exclusions": "除外項目",
  "Unknown valuations": "評価額不明",
  "Stale items": "更新停滞",
  "Actual vs normalized spending": "実績支出 vs 平準化支出",
  "Forward cash calendar": "先行キャッシュカレンダー",
  "First deficit": "最初の資金不足",
  "No shortfall within horizon": "期間内の資金不足なし",
  "Add cashflow entry": "収支明細を追加",
  "Date": "日付",
  "Category": "カテゴリ",
  "Description": "内容",
  "Save entry": "収支を保存",
  "Goal funding timeline": "目標の資金充足タイムライン",
  "Add financial goal": "目標を追加",
  "Target amount": "目標金額",
  "Deadline": "期限",
  "Priority": "優先度",
  "Allow FX conversion": "通貨換算を許可",
  "Save goal": "目標を保存",
  "Plan versions & non-destructive compare": "プラン版管理と非破壊比較",
  "Save current plan": "プランを保存",
  "Compare plans": "プラン比較",
  "Deterministic projection & zero-return baseline": "決定論的予測とゼロリターン基準",
  "Seeded long-horizon Monte Carlo": "シード再現型・長期モンテカルロ",
  "Horizon (months)": "期間（月）",
  "Paths": "試行回数",
  "Seed": "シード値",
  "Run projection": "決定論予測を実行",
  "Run Monte Carlo": "モンテカルロ実行",
  "Forecast fan chart (P10 / P50 / P90)": "予測ファンチャート（P10 / P50 / P90）",
  "Saved runs & replay": "保存済み実行履歴と再実行",
  Replay: "再実行",
  "Integrated household stress": "統合家計ストレステスト",
  "Equity shock (%)": "株式ショック（%）",
  "FX shock vs base (%)": "為替ショック（対基準通貨 %）",
  "FX currency": "対象通貨",
  "Housing support loss / mo": "住宅補助喪失（月額）",
  "Business draw drop / mo": "事業配当減少（月額）",
  "Early FX payment": "前倒し外貨支払",
  "Run household stress": "家計ストレスを実行",
  "What breaks first?": "最初にどこが破綻するか",
  "Before vs after stress": "ストレス前後の比較",
  "Goal-aware allocation proposal": "目標連動の資産配分案",
  "Propose allocation": "配分案を作成",
  "Certification blocked": "認証ブロック（自動実行なし）",
  "Certified upstream": "上流最適化検証済み",
  "Loading personal wealth workspace...": "家計資産ワークスペースを読み込み中...",
  Retry: "再試行",
  Archive: "アーカイブ",
  Delete: "削除",
  "months": "ヶ月",
  "FX constrained": "通貨制約あり",
  "On track": "順調",
  "Underfunded": "不足あり",
  "Funded": "充足済",
  "Protected": "保護枠",
  "Known subtotal": "把握済み小計",
  "Unmodeled exposure": "モデル対象外エクスポージャー",
  "Price effect": "価格要因",
  "FX effect": "為替要因",
  "Compounded interaction": "複合交差要因",
};

export function pwT(lang: SupportedLanguage, en: string): string {
  return lang === "ja" ? (JA[en] ?? en) : en;
}

export function formatMoney(amount: number | null | undefined, currency: string): string {
  if (amount == null || !Number.isFinite(amount)) return "—";
  const ccy = (currency || "JPY").toUpperCase();
  const decimals = ccy === "JPY" ? 0 : 2;
  try {
    return new Intl.NumberFormat("en-US", {
      style: "currency",
      currency: ccy,
      minimumFractionDigits: decimals,
      maximumFractionDigits: decimals,
    }).format(amount);
  } catch {
    return `${ccy} ${amount.toLocaleString("en-US", {
      minimumFractionDigits: decimals,
      maximumFractionDigits: decimals,
    })}`;
  }
}

export function formatSignedMoney(amount: number | null | undefined, currency: string): string {
  if (amount == null || !Number.isFinite(amount)) return "—";
  const sign = amount > 0 ? "+" : amount < 0 ? "-" : "";
  return `${sign}${formatMoney(Math.abs(amount), currency)}`;
}

export function formatPct(val: number | null | undefined, digits = 1): string {
  if (val == null || !Number.isFinite(val)) return "—";
  return `${(val * 100).toFixed(digits)}%`;
}
