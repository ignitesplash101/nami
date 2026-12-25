import { formatPercent } from "../charts";
import { registerJaErrorPresentations } from "../errorCopy";
import type { ErrorPresentationMap } from "../errorCopy";
import type { RiskDiagnostic } from "../types";
import type { JaBundle } from "./index";

const PRESENTATIONS_JA: ErrorPresentationMap = {
  rate_limited: () => ({
    message: "リクエストが集中しています。少し時間をおいて再試行してください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  budget_exhausted: () => ({
    message: "1日のLLM予算上限に達しました。翌日（00:00 UTC）に再開します。",
    cta: "wait_tomorrow",
    ctaLabel: null
  }),
  run_cap: () => ({
    message: "1日のシナリオ実行上限に達しました。翌日（00:00 UTC）に再開します。",
    cta: "wait_tomorrow",
    ctaLabel: null
  }),
  expired: () => ({
    message:
      "このシナリオのサーバーキャッシュ有効期限が切れました。シナリオを再実行してから再度調整してください。",
    cta: "rerun",
    ctaLabel: "シナリオを再実行"
  }),
  too_large: () => ({
    message:
      "保存データが大きすぎます。メモやタグを減らすか、テーマ感応度を実行する前に保存してください。",
    cta: "reduce_size",
    ctaLabel: null
  }),
  validation: (detail) => ({ message: detail, cta: null, ctaLabel: null }),
  rerun_required: (detail) => ({
    message: `${detail} — この編集はシナリオ本体を変更するため、新規の再実行が必要です。`,
    cta: "rerun",
    ctaLabel: "再実行フォームに入力"
  }),
  marking_unavailable: () => ({
    message:
      "最新の終値または為替レートを取得できないため安全側で中断しました。しばらく待ってから再試行するか、「ウェイト」モードに切り替えてください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  auth: (detail) => ({ message: detail, cta: null, ctaLabel: null }),
  forbidden: () => ({
    message: "この操作には管理者モードが必要です（セッション期限切れの可能性があります）。",
    cta: "unlock",
    ctaLabel: "解除"
  }),
  network: (detail) => ({
    message: detail.startsWith("Connection dropped")
      ? "実行中に接続が途切れました。サーバー側で計算が完了してキャッシュに保存されている場合、再試行は即座に完了します。"
      : detail.startsWith("Connection was interrupted while loading")
        ? "読み込み中に接続が中断されました。回線復帰またはタブ復帰時に自動再接続します。"
        : "ネットワークエラーが発生しました。接続をご確認のうえ再試行してください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  timeout: () => ({
    message:
      "応答がタイムアウトしました。サーバー側で処理が継続している可能性があるため、少し待って再試行してください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  cancelled: () => ({ message: "実行をキャンセルしました。", cta: null, ctaLabel: null }),
  unavailable: (detail) => ({
    message: /^\d{3}\s/.test(detail)
      ? "サービスが一時的に利用できません。しばらくしてから再試行してください。"
      : detail,
    cta: "retry",
    ctaLabel: "再試行"
  }),
  unknown: (detail) => ({ message: detail, cta: "retry", ctaLabel: "再試行" })
};

registerJaErrorPresentations(PRESENTATIONS_JA);

function signedPct1(value: unknown): string {
  const num = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(num)) return "—";
  return `${num > 0 ? "+" : ""}${formatPercent(num, 1)}`;
}

function signedBps(value: unknown): string {
  const num = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(num)) return "—";
  const bps = num * 10_000;
  const rounded = Math.abs(bps - Math.round(bps)) < 0.05 ? Math.round(bps).toString() : bps.toFixed(1);
  return `${bps > 0 ? "+" : ""}${rounded} bps`;
}

function formatDiagnosticJa(
  diagnostic: RiskDiagnostic,
  fName: (key: string) => string
): string {
  const ev = diagnostic.evidence;
  const fList = diagnostic.factors.map(fName).join("、");

  switch (diagnostic.kind) {
    case "envelope_direction_conflict": {
      const target = diagnostic.factors[0] ? fName(diagnostic.factors[0]) : "対象ファクター";
      return `${target} のショック方向が選定された類似イベントの平均方向と逆になっています。ナラティブがこの乖離を説明しているか確認してください。`;
    }
    case "band_coverage": {
      const material =
        typeof ev.material === "number" ? Math.round(ev.material) : diagnostic.factors.length;
      const unbanded =
        typeof ev.unbanded === "number" ? Math.round(ev.unbanded) : diagnostic.factors.length;
      return `主要なファクターショック ${material} 件中 ${unbanded} 件は、裏付けとなる類似イベントが3件未満です（${fList}）。これらの変動幅は判断値として扱ってください。`;
    }
    case "correlation_conflict": {
      const left = diagnostic.factors[0] ? fName(diagnostic.factors[0]) : "";
      const right = diagnostic.factors[1] ? fName(diagnostic.factors[1]) : "";
      const corr = typeof ev.correlation === "number" ? ev.correlation : 0;
      if (corr < 0) {
        return `${left} と ${right}：過去に負の相関が強いファクター同士に同符号の明示ショックが設定されています。シナリオのナラティブがこの動きを裏付けているか確認してください。`;
      }
      return `${left} と ${right}：過去に正の相関が高いファクター同士に逆符号の明示ショックが設定されています。シナリオのナラティブがこのローテーションを裏付けているか確認してください。`;
    }
    case "conditional_cross_credit": {
      const target = diagnostic.factors[0] ? fName(diagnostic.factors[0]) : "対象ファクター";
      return `${target} はシナリオで明示的なショックが設定されていないにもかかわらず、完全条件付き分布による相関クレジットを受け取っています。因果的なドライバーと解釈しないでください。`;
    }
    case "scenario_vs_replay": {
      const total = signedPct1(ev.scenario_total_pnl);
      const lo = signedPct1(ev.replay_min_pnl);
      const hi = signedPct1(ev.replay_max_pnl);
      if (ev.direction === "milder") {
        return `シナリオ合計P&L（${total}）は、選定された全類似イベントをこのポートフォリオで再現した範囲（${lo} 〜 ${hi}）より緩やかです。提案ショックが根拠データより控えめなため、類似イベント選定やショック幅の妥当性を確認してください。`;
      }
      return `シナリオ合計P&L（${total}）は、選定された全類似イベントをこのポートフォリオで再現した範囲（${lo} 〜 ${hi}）より厳しい水準です。類似実績を超える深刻度がナラティブで裏付けられているか確認してください。`;
    }
    case "low_regression_r2": {
      const ticker = String(ev.ticker ?? "");
      const r2 = typeof ev.r2 === "number" ? ev.r2.toFixed(2) : "—";
      const nObs = typeof ev.n_obs === "number" ? Math.round(ev.n_obs) : "—";
      return `${ticker} の週次リターン分散に対するファクターモデルの説明力が低い状態です（R² = ${r2}、観測週数 n = ${nObs}）。ファクター由来のP&Lはこの銘柄のシナリオ・リスクを過小評価している可能性があります。`;
    }
    case "low_regression_dof": {
      const ticker = String(ev.ticker ?? "");
      const obsPerParam = typeof ev.obs_per_param === "number" ? ev.obs_per_param.toFixed(1) : "—";
      const nObs = typeof ev.n_obs === "number" ? Math.round(ev.n_obs) : "—";
      const pEff = typeof ev.p_eff === "number" ? ev.p_eff.toFixed(1) : "—";
      return `${ticker} は有効パラメータあたりの観測数が ${obsPerParam} 件と不足しています（n = ${nObs}、有効パラメータ数 p_eff = ${pEff}）。ベータ推定の不確実性が高いため、ファクター由来のP&Lおよび寄与度は参考値として扱ってください。`;
    }
    case "position_loss_exceeds_100pct": {
      const ticker = String(ev.ticker ?? "");
      const rawRet = typeof ev.modeled_return === "number" ? ev.modeled_return : Number(ev.modeled_return);
      const ret = signedPct1(ev.modeled_return);
      if (Number.isFinite(rawRet) && rawRet > 0) {
        return `${ticker} のショートポジションに対するモデル化騰落率が ${ret} となり、元本を超える損失水準です。線形ファクターモデルは上限クランプを行わないため、ショートスクイーズ相当の損失として扱ってください。`;
      }
      return `${ticker} のモデル化リターンが ${ret} となっています。線形ファクターモデルは −100% で下限クランプを行わないため、ポジション全損相当として扱ってください。`;
    }
    case "periphery_magnitude": {
      const ticker = String(ev.ticker ?? "");
      const shock = signedPct1(ev.shock);
      return `${ticker} に対する個別（ペリフェリー）ショックは ${shock} と大幅な単独エピソード変動です。この規模の個別ストレスがナラティブで裏付けられているか確認してください。`;
    }
    case "periphery_dominance": {
      const ticker = String(ev.ticker ?? "");
      return `${ticker} のモデル化P&Lはファクターモデルではなく個別銘柄（ペリフェリー）ショックが主因となっています。ファクター寄与度ビューではこの銘柄の結果を説明できません。`;
    }
    case "covariance_tension": {
      const targetKey = diagnostic.factors[0];
      const target = targetKey ? fName(targetKey) : "主要ファクター";
      const dist = typeof ev.mahalanobis_d === "number" ? ev.mahalanobis_d.toFixed(1) : "—";
      const dof = typeof ev.dof === "number" ? Math.round(ev.dof) : "—";
      const horizon = typeof ev.horizon_weeks === "number" ? ev.horizon_weeks.toFixed(1) : "—";
      const fmtShock = targetKey === "TNX" ? signedBps : signedPct1;
      const proposed = fmtShock(ev.proposed_shock);
      const implied = fmtShock(ev.implied_shock);
      const zVal =
        typeof ev.max_cond_z === "number"
          ? `${ev.max_cond_z > 0 ? "+" : ""}${ev.max_cond_z.toFixed(1)}σ`
          : "—";
      return `提案ショック群が過去3年のLedoit–Wolf共分散構造から大きく乖離しています（マハラノビス距離 d = ${dist}、自由度 ${dof}、${horizon}週換算）。最大の条件付き乖離は ${target}（想定 ${proposed} に対し他ショックからの推計 ${implied}、z = ${zVal}）です。相関の高いETF間の逆方向ショックが意図的か確認してください。`;
    }
    case "index_consistency": {
      const acwi = signedPct1(ev.acwi_shock);
      const spy = signedPct1(ev.spy_shock);
      const efa = signedPct1(ev.efa_shock);
      const em = signedPct1(ev.implied_em);
      return `グローバル株式 (ACWI ${acwi}) のショック幅が米国大型株 (SPY ${spy})・米国除く先進国株式 (EFA ${efa}) と整合していません。ACWI の概算構成比（米国64%・先進国除く米国25%・新興国11%）から逆算すると、新興国株が市場全体と逆方向の ${em} と暗黙仮定されています。`;
    }
    case "periphery_vol_outlier": {
      const ticker = String(ev.ticker ?? "");
      const shock = signedPct1(ev.shock);
      const zIdio = typeof ev.z_idio === "number" ? ev.z_idio.toFixed(1) : "—";
      const hVol = signedPct1(ev.episode_idio_vol ?? ev.horizon_idio_vol);
      return `${ticker} の個別（ペリフェリー）ショック ${shock} は、期間換算の固有ボラティリティ（${hVol}）の ${zIdio}σ に相当する極端な変動です。固有ストレス幅の妥当性を確認してください。`;
    }
    case "outside_analog_range": {
      const count = diagnostic.factors.length;
      return `アナログレンジ外のショック: ${fList}（${count}件）が選択された類似イベントの過去最小〜最大レンジを超えています。現在の市場レジーム差に基づく想定か確認してください。`;
    }
    default:
      return diagnostic.message;
  }
}

export const JA_BUNDLE: JaBundle = {
  strings: {
    // Shell & Topbar
    "Skip to workbench": "ワークベンチへスキップ",
    "Portfolio scenario explorer": "ポートフォリオ・シナリオ分析",
    "Hypothetical stress explorer": "仮想ストレス・エクスプローラー",
    "Demo mode": "デモモード",
    "admin": "管理者",
    "loading": "読込中",
    "No portfolio": "ポートフォリオ未選択",
    "Open portfolio and access setup": "ポートフォリオ・アクセス設定を開く",
    "Open operations console": "運用コンソールを開く",
    "Operations console": "運用コンソール",
    "Open command palette": "コマンドパレットを開く",
    "Command palette (Ctrl/⌘ + K)": "コマンドパレット (Ctrl/⌘ + K)",
    "Switch to light theme": "ライトテーマへ切替",
    "Switch to dark theme": "ダークテーマへ切替",
    "Open methodology": "メソドロジーを開く",
    "Methodology": "メソドロジー",
    "Switch language to Japanese": "日本語に切り替え",
    "Switch language to English": "英語に切り替え",
    "Hypothetical stress tool; not a forecast, not investment advice, not regulatory stress testing, not a substitute for institutional risk management.":
      "仮想ストレス分析ツールです。予測、投資助言、規制ストレステスト、または機関投資家向けリスク管理の代替ではありません。",
    "nami — scenario explorer · educational/research use only":
      "nami — シナリオ・エクスプローラー · 教育・研究用途限定",
    "Admin session expired — unlock again to continue using admin features.":
      "管理者セッションの有効期限が切れました。管理機能を利用するには再度ロック解除してください。",
    "Unlock": "解除",
    "Scenario results": "シナリオ分析結果",
    "Type a command…": "コマンドを入力…",
    "No matching commands": "一致するコマンドがありません",
    "Sector breakdown": "セクター別内訳",
    "Country breakdown": "国別内訳",
    "Sector": "セクター",
    "Country": "国",
    "Contribution to P&L": "P&L寄与度",
    "Model diagnostics": "モデル診断",
    "Risk diagnostics": "リスク診断",
    "Conditional attribution unavailable for this result — showing the engine's naive algebra.":
      "この結果では条件付き寄与分解が利用できないため、単純線形寄与を表示しています。",

    // Workbench Areas
    "Workbench areas": "ワークベンチ領域",
    "Scenario": "シナリオ",
    "Your book": "ポートフォリオ",
    "Optimize": "最適化",
    "Go to Optimize": "最適化スタジオへ移動",
    "Compare": "並列比較",
    "Library": "ライブラリ",

    // Rail & Portfolio
    "Portfolio": "ポートフォリオ",
    "Portfolio source": "ポートフォリオ種別",
    "Sample": "サンプル",
    "My portfolios": "マイポートフォリオ",
    "Custom": "カスタム",
    "Admin portfolios": "管理者ポートフォリオ",
    "Saved portfolios": "保存済みポートフォリオ",
    "Saved portfolio holdings": "保存済みポートフォリオの保有銘柄",
    "Edit in Custom": "カスタムで編集",
    "New portfolio": "新規ポートフォリオ",
    "New": "新規",
    "Manage in Library": "ライブラリで管理",
    "Default": "デフォルト",
    "Save to my portfolios": "マイポートフォリオに保存",
    "Update saved": "保存済みを更新",
    "Save as new": "別名で保存",
    "Unlink": "リンク解除",
    "Saving…": "保存中…",
    "Set as default portfolio": "デフォルトポートフォリオに設定",
    "Paste CSV / rows": "CSV / 銘柄行を貼付",
    "Close paste": "貼付欄を閉じる",
    "Paste holdings CSV or rows": "保有銘柄CSVまたは行を貼り付け",
    "Apply pasted rows": "貼り付けた行を適用",
    "New portfolio name": "新規ポートフォリオ名",
    "Portfolio description": "ポートフォリオ説明",
    "Create": "作成",
    "Use": "使用",
    "Edit": "編集",
    "Confirm delete": "削除を確定",
    "Notes": "メモ",
    "Save current holdings as snapshot": "現在の保有銘柄をスナップショット保存",
    "No snapshots yet for this portfolio.": "このポートフォリオのスナップショットはまだありません。",
    "Replace": "置き換える",
    "Keep both": "両方残す",
    "Replaced": "置き換え済み",
    "Deposit": "入金",
    "Withdrawal": "出金",
    "Dividend": "配当",
    "Interest": "利息",
    "Fee": "手数料",
    "Tax": "税金",
    "Transfer": "振替",
    "Load": "読込",
    "Loading...": "読み込み中...",
    "Sample book": "サンプル・ポートフォリオ",
    "Portfolio name": "ポートフォリオ名",
    "Benchmark (optional)": "ベンチマーク（任意）",
    "Holding units": "保有単位",
    "Weights": "ウェイト",
    "Shares (MTM)": "株数 (MTM)",
    "Ticker": "ティッカー",
    "Shares": "株数",
    "Weight": "ウェイト",
    "Add row": "行を追加",
    "Add cash": "キャッシュ追加",
    "Validate": "検証",
    "Enter share counts. nami marks each position to the as-of close, converts to USD, and derives weights — true mark-to-market.":
      "株数を入力してください。基準日終値と為替でUSD時価評価し、時価ウェイトを導出します（時価評価MTM）。",
    "Weights may be decimals near 1.0 or percentages near 100.":
      "ウェイトは合計1.0の小数、または100%表記で入力できます。",
    "No holdings available.": "保有銘柄がありません。",
    "Top {count} · {coverage} of book": "上位 {count} 銘柄 · 全体の {coverage}",
    "+{count} more": "他 {count} 銘柄",
    "Largest holdings": "上位保有銘柄",
    "Benchmark:": "ベンチマーク:",

    // Access Panel
    "Admin mode": "管理者モード",
    "Visitor mode": "ビジターモード",
    "Unrestricted controls are enabled for this browser session.":
      "このブラウザセッションでは全管理機能が有効です。",
    "Visitors can run any scenario on the sample portfolios.":
      "ビジターモードではサンプル・ポートフォリオに対して任意シナリオを実行できます。",
    "Return to visitor mode": "ビジターモードに戻る",
    "Admin passcode": "管理者パスコード",
    "Open-source self-hosting": "オープンソースでセルフホスト",
    "Private portfolios, optimizer, and MCP are available when you self-host nami (MIT).":
      "独自ポートフォリオ・最適化・MCP は MIT ライセンスでセルフホスト利用できます。",
    "Most useful to you? (anonymous, no info collected)":
      "関心のある機能（匿名・個人情報収集なし）",
    "Anonymous feature interest": "匿名の機能アンケート",
    "Custom portfolios": "独自ポートフォリオ",
    "Optimizer": "最適化",
    "Multi-horizon": "複数期間",
    "MCP server": "MCP 連携",
    "Thanks — counted anonymously.": "ありがとうございます（匿名集計済み）。",
    "Self-host on GitHub": "GitHub でセルフホスト",

    // Scenario Composer
    "Author or seed a stress narrative": "ストレスシナリオを作成・選択",
    "Explore a stress narrative": "ストレスシナリオを探索",
    "Example scenarios": "サンプルシナリオ",
    "Scenario text": "シナリオ内容",
    "Seeded from {name}": "元シナリオ: {name}",
    "Describe a market shock in plain English.":
      "想定する市場ショックを自然言語で記述してください（日本語・英語どちらでも可）。",
    "Run hypothetical stress": "仮想ストレスを実行",
    "Running pipeline...": "パイプライン実行中...",

    // Run Progress
    "Cache hit": "キャッシュヒット",
    "Loaded a previously computed result for this scenario.":
      "同一条件の計算済み結果をキャッシュから読み込みました。",
    "Checking cache": "キャッシュ照会中",
    "Fetching market data": "マーケットデータ取得中",
    "Selecting historical analogs": "過去類似イベントを選定中",
    "Computing analog envelope": "実証エンベロープを計算中",
    "Grounding narrative in recent news": "最新ニュースで根拠を検証中",
    "Estimating factor betas": "ファクターベータを推定中",
    "Computing attribution": "寄与度分解を計算中",
    "Cancel run": "実行をキャンセル",
    "Cancelling stops this view; the server may still finish and warm the cache, so retrying can be instant.":
      "キャンセルすると表示を停止します。サーバー側の計算が完了してキャッシュに保存された場合、再実行は即座に返ります。",

    // Results Empty & Answer Band
    "No scenario run yet": "まだシナリオは実行されていません",
    "Describe a market shock in plain English above — or tap an example — and run it. nami models what it could do to this portfolio and shows the evidence behind every number.":
      "上のフォームに市場ショックを入力するかサンプルを選択して実行してください。ポートフォリオへの仮想影響と、すべての数値の根拠を可視化します。",
    "Or explore this book first — free factor profile & event replay →":
      "まずは無料でポートフォリオ分析・過去イベント再現を試す →",
    "Every run shows how the shock travels: the move on each market driver, what that driver did in matched historical events, and what it does to this portfolio.":
      "実行ごとにショックの波及経路を表示します。各ドライバーの変動幅、過去類似局面での実績、そしてポートフォリオ損益への影響を一覧できます。",
    "Impact summary": "インパクト要約",
    "Portfolio P&L": "ポートフォリオ損益",
    "Top driver": "最大ドライバー",
    "Active vs {ticker}": "対 {ticker} アクティブ",
    "relative to the benchmark": "ベンチマーク対比",
    "Evidence": "根拠データ",
    "{analogs} historical events · {citations} sources": "類似イベント {analogs} 件 · 参照ソース {citations} 件",
    "single-name noise": "個別銘柄ノイズ",
    "of the portfolio": "ポートフォリオ比",
    "of the P&L": "損益への寄与",
    "{value} on {nav}": "{nav} に対し {value}",

    // Evidence Block
    "Evidence & bounds": "根拠とレンジ境界",
    "Scenario (base)": "シナリオ（ベース）",
    "±1σ idio dispersion": "±1σ 固有リスク分散",
    "Envelope bounds": "エンベロープ境界",
    "Milder to harsher": "軽度〜重度",
    "{mild}× to {severe}×": "{mild}倍〜{severe}倍",
    "Milder to harsher scales every shock by the same factor — how the result scales, not how likely it is. ":
      "軽度〜重度は全ショックを同じ倍率で拡縮した結果で、起こりやすさを示すものではありません。",
    "Analog replay": "類似イベント・リプレイ",
    "{n} analogs": "類似 {n} 件",
    "{n} banded": "帯域適用 {n} 件",
    "{n} held": "固定 {n} 件",
    "Per-analog replay detail ({n})": "類似イベント別リプレイ内訳（{n} 件）",
    "{covered}/{total} factors": "{covered}/{total} ファクター",
    "The ±1σ idiosyncratic band is a dispersion floor — not a confidence interval. ":
      "±1σ 固有リスク帯域は分散の下限（フロア）であり、信頼区間ではありません。",
    "Envelope bounds push each banded shock to its adverse (or favorable) analog-envelope edge — an evidence-base bound, not a joint scenario. ":
      "エンベロープ境界は帯域対象ショックを不利側・有利側端点へ振った根拠範囲であり、同時発生シナリオではありません。",
    "Analog rows push each selected event's realized factor moves through this book's current betas — historical replay, not a forecast.":
      "類似イベント行は過去局面の実現ファクター変動を現在ベータに通した歴史リプレイであり、予測ではありません。",

    // Results Toolbar & Quick What-If
    "Result actions": "結果操作",
    "Save scenario": "シナリオ保存",
    "Copy brief": "要約コピー",
    "Brief copied": "コピー済み",
    "Export all": "一括エクスポート",
    "Preparing export…": "出力準備中…",
    "Adjust shocks": "ショック調整",
    "Edit & re-run": "編集して再実行",
    "Portfolio value": "運用額 (NAV)",
    "stressed": "ストレス後",
    "marked": "時価評価済",
    "Quick What-If": "クイック感度分析",
    "Severity scale": "ショック倍率",
    "Cash cushion": "キャッシュ緩衝",
    "What-If P&L": "試算 P&L",
    "What-If NAV": "試算ストレス後 NAV",
    "Drawdown buffered": "損失軽減効果",
    "Reset": "リセット",
    "Instant linear what-if overlay — canonical results and exports remain unchanged.":
      "線形近似による即時クライアント試算です。正規結果およびエクスポート内容は変更されません。",

    // Results Sub-tabs
    "Drivers": "主要ドライバー",
    "Positions": "銘柄・構成",
    "Story": "根拠・解説",
    "Adjust": "ショック調整",
    "Advanced": "高度な分析",
    "What drove the P&L": "損益の主要ドライバー",
    "Each driver's scenario move, checked against matched historical events, and its effect on this portfolio":
      "各ドライバーの想定変動幅（過去類似実績と照合）とポートフォリオ損益への影響",
    "Systematic contribution waterfall — explicit conditional Shapley":
      "システマティック寄与ウォーターフォール（明示ショック条件付きShapley）",
    "Move → effect": "変動 → 影響",
    "Waterfall": "ウォーターフォール",
    "By group": "グループ別",
    "How the attribution works →": "寄与度分解の仕組みを読む →",
    "Factor shocks and attribution": "ファクターショックと寄与度一覧",
    "Factor": "ファクター",
    "Shock": "ショック幅",
    "P&L contrib": "P&L寄与",
    "Reasoning": "根拠・理由",
    "Which holdings take the hit": "影響を受ける保有銘柄",
    "Each holding's effect on the portfolio, largest first":
      "ポートフォリオ損益への影響が大きい順の銘柄別内訳",
    "Name-level contribution": "銘柄別寄与度",
    "Periphery": "個別ショック",
    "Total": "合計",
    "Position valuation — original → stressed": "ポジション評価額（現在 → ストレス後）",
    "Value": "評価額",
    "Stressed": "ストレス後",
    "Mark": "評価価格",
    "Narrative & analog evidence": "シナリオ解説と類似イベント根拠",
    "Grounded narrative": "根拠付きナラティブ",
    "Historical analogs": "過去類似イベント",
    "Event": "イベント",
    "Window": "対象期間",
    "Why relevant": "選定理由",
    "Which themes matter most": "主要テーマ感応度（実験的）",
    "Run theme sensitivity": "テーマ感応度を実行",
    "Cancel": "キャンセル",
    "Sub-narrative": "サブテーマ",
    "Shapley P&L": "Shapley P&L",
    "Relative": "構成比",

    // Transmission & Holding Charts
    "Driver": "ドライバー",
    "Scenario move": "想定変動",
    "Effect on your P&L": "損益への影響",
    "Beyond every matched event": "全類似実績を超過",
    "Show all {n} drivers": "全 {n} ドライバーを表示",
    "Show the largest drivers only": "主要ドライバーのみ表示",
    "Market drivers": "市場ファクター計",
    "Company-specific": "個別銘柄計",
    "Unreconciled": "未照合差額",
    "Modeled total": "モデル化合計",
    "One matched historical event": "過去類似イベント実績",
    "Typical range (p10–p90)": "典型レンジ (p10–p90)",
    "Each move is scaled to its own history; effects share one scale.":
      "想定変動は各ファクター固有スケール、損益影響は共通スケールで表示。",
    "Company-specific part": "個別ショック寄与分",
    "Show all {n} holdings": "全 {n} 銘柄を表示",
    "Show the largest only": "上位銘柄のみ表示",

    // Book Area, Profile, Event Replay & Factor Sandbox
    "Current book": "選択中のポートフォリオ",
    "Free, no LLM": "無料・LLM不使用",
    "Pre-run analytics": "事前ポートフォリオ分析",
    "Pure engine math, no LLM call.": "ファクターエンジンのみで計算（LLM呼び出しなし）。",
    "Book profile": "ファクター分析",
    "Event replay": "過去イベント再現",
    "Stress sandbox": "ストレス試算",
    "Profile this book": "ファクター分析を実行",
    "Replay every historical event": "全過去イベントを再現",
    "Computing…": "計算中…",
    "Loading historical events…": "過去イベント読込中…",
    "Filter events by keyword…": "イベント名・タグで検索…",
    "All tags": "すべて",
    "Event tags": "イベントのタグ",
    "Explore similar": "類似シナリオ作成",
    "Days": "日数",
    "Modeled P&L": "モデル化 P&L",
    "Coverage": "カバー率",
    "Instant factor stress sandbox": "即時ファクター・ストレス試算",
    "Dial hypothetical shocks against this book's estimated factor betas. Zero LLM calls, unbanded inputs.":
      "推定済みポートフォリオ・ベータに任意の仮設ショックを適用して即時試算します（LLM不使用・エンベロープ制約なし）。",
    "Estimated factor P&L": "試算ファクター P&L",
    "Clear shocks": "ショックをクリア",
    "Equity Crash": "株式急落",
    "Rates Surge": "金利急騰",
    "Oil & Inflation": "原油・インフレ急伸",
    "Flight to Quality": "質への逃避",
    "Run Book profile first to load this portfolio's factor betas for instant stress testing.":
      "まず「ファクター分析」を実行してポートフォリオ・ベータを算出すると、即時ストレス試算が利用できます。",

    // Compare Area
    "Side-by-side comparison": "シナリオ並列比較",
    "Compare any two scenarios from this session across headline P&L, drivers, and holdings — zero extra LLM calls.":
      "このセッションで実行・閲覧した任意の2つのシナリオについて、損益・ドライバー・銘柄別の差分を並べて比較します（追加LLMコスト不要）。",
    "Run or open at least two scenarios to compare them side by side.":
      "並列比較するには、シナリオを2回以上実行（またはライブラリから閲覧）してください。",
    "Scenario A": "シナリオ A",
    "Scenario B": "シナリオ B",
    "Swap A ↔ B": "A と B を入替",
    "Open in Results": "結果画面で開く",
    "Delta (B − A)": "差分 (B − A)",
    "Factor attribution comparison": "ファクター寄与の比較",
    "Holding impact comparison": "銘柄別影響の比較",
    "Shock A": "ショック A",
    "Shock B": "ショック B",
    "Contrib A": "寄与 A",
    "Contrib B": "寄与 B",
    "Impact A": "影響 A",
    "Impact B": "影響 B",
    "Active return": "アクティブリターン",
    "Analog median": "類似中央値",
    "Analog average": "類似平均",
    "Recent session runs ({n})": "このセッションの履歴（{n} 件）",

    // Library
    "Saved scenarios": "保存済みシナリオ",
    "Saved portfolios & snapshots": "保存済みポートフォリオ & スナップショット",
    "browse, reopen, tag-filter": "閲覧・再表示・タグ絞り込み",
    "named books · dated snapshots": "名前付きポートフォリオ · 日付スナップショット",

    // Command Palette
    "Run scenario": "シナリオを実行",
    "Go to Scenario": "シナリオ画面へ",
    "Go to Your book": "ポートフォリオ分析へ",
    "Go to Compare": "並列比較へ",
    "Go to Library": "ライブラリへ",
    "Open portfolio & access setup": "ポートフォリオ・アクセス設定を開く",
    "Toggle dollars / percent view": "ドル / パーセント表示を切替",
    "Lock (return to visitor mode)": "ロック（ビジターモードへ戻る）",
    "Switch to Japanese (日本語)": "日本語に切り替え",
    "Switch to English": "英語 (English) に切り替え",
    "Connection interrupted — reconnecting to the live run…":
      "接続が一時的に途切れました — 実行中の処理に再接続しています…",

    // Phase 49: Stress Pack, Coherence Completion, Hedge Explorer, Tearsheet & Share Links
    "Stress pack": "9シナリオ一括",
    "9-scenario stress pack": "9シナリオ一括ストレス評価",
    "Score all 9 scenarios": "全9シナリオを一括試算",
    "Refresh active book": "選択中ブックを再試算",
    "Scoring 9 scenarios…": "9シナリオを算出中…",
    "Score any custom tickers ($0 LLM)": "任意ティッカーで試算（無料）",
    "Hide custom tickers": "カスタム入力を閉じる",
    "Fill example": "サンプルを入力",
    "Tickers & weights (comma, newline, or CSV)": "ティッカーとウェイト（カンマ・改行・CSV）",
    "Run stress pack on pasted book": "入力したポートフォリオで9シナリオ試算",
    "Weights auto-normalize to 100%; omit weights for equal-weight. Uses Yahoo Finance tickers (e.g. NVDA, 7203.T, GLD).":
      "ウェイトは自動で100%正規化されます（数値省略で均等配分）。Yahoo Financeのティッカー表記に対応（例: NVDA, 7203.T, GLD）。",
    "Vulnerability scorecard": "脆弱性スコアカード",
    "Worst scenario": "最悪シナリオ",
    "Most resilient": "最耐性シナリオ",
    "Most fragile factor": "最大リスクファクター",
    "Most impacted holding": "最大影響銘柄",
    "Largest cumulative drawdown driver": "全9シナリオ累計の最大下落要因",
    "Avg across 9 scenarios:": "9シナリオ平均:",
    "Top drivers": "主要ドライバー",
    "Source": "ショック根拠",
    "Macro shocks": "マクロ試算",
    "Top hit:": "最大影響:",
    "Deep run": "詳細分析",
    "Illustrative NAV": "試算運用額",
    "Complete correlated factors": "相関ファクターを自動補完",
    "Completing…": "補完計算中…",
    "You set": "指定",
    "Stated": "指定",
    "Implied": "連想補完",
    "Shock coherence & correlated completion": "ショック整合性と相関補完",
    "Covariance coherence & correlated completion": "共分散整合性・相関ファクター補完",
    "Check shock coherence": "整合性をチェック",
    "Computing covariance…": "共分散を計算中…",
    "Direct shocked factors P&L": "明示ショックのみの P&L",
    "Modeled factor P&L (completed)": "モデル化ファクター P&L（補完込み）",
    "With correlated completion": "相関補完込みの P&L",
    "Unshocked correlation spillover": "未指定ファクターの波及差分",
    "Horizon / Ledoit–Wolf δ": "想定期間 / 縮小係数 δ",
    "Largest implied moves on unshocked factors:": "未指定ファクターへの主な推計波及:",
    "Largest conditional tensions (proposed vs. covariance-implied):":
      "共分散構造から最も乖離しているショック（想定 vs 条件付き推計）:",
    "Hedge / rebalance shift": "ヘッジ・リバランス配分",
    "Hedge sleeve": "ヘッジ先スリーブ",
    "Shift sleeve:": "振替先:",
    "Tearsheet": "ティアシート",
    "Rendering…": "画像生成中…",
    "Download visual tearsheet": "ビジュアル・ティアシート (PNG) をダウンロード",
    "Download 1600×1040 PNG tearsheet": "1600×1040 PNG ティアシートを保存",
    "Share link": "共有リンク",
    "Creating link…": "リンク作成中…",
    "Link copied": "リンクをコピー済",
    "Share link copied": "共有リンクをコピーしました",
    "Create read-only share link": "閲覧専用の共有リンクを作成",
    "Viewing shared read-only snapshot": "閲覧専用の共有スナップショットを表示中",
    "expires": "有効期限",
    "Dismiss": "閉じる",
    "Dismiss notification": "通知を閉じる",
    "How the scenario reaches this portfolio": "シナリオがポートフォリオに波及する経路",
    "Loading cached result": "保存済みの結果を読み込み中",
    "Running scenario": "シナリオを実行中",
    "Scenario complete": "シナリオの試算が完了しました",
    "modeled portfolio P&L": "モデル化ポートフォリオ P&L",
    "View": "表示",
    "This shared snapshot link is unavailable or expired.": "この共有リンクは無効か、有効期限が切れています。",
    "Could not reach nami to open this shared snapshot. Check your connection and reload.": "共有スナップショットを開けませんでした。通信状況を確認して再読み込みしてください。",

    // Phase 50: Complete Japanese Localization & Free T-1 JPY Display
    "Loading methodology…": "メソドロジーを読み込み中…",
    "Audit": "監査診断",
    "Methodology diagnostics": "手法・寄与度 監査診断",
    "Audit views — same total, different credit-splitting rules.":
      "監査用ビュー — 合計P&Lは同一で、ファクター間の配分ルールのみ異なります。",
    "Naive algebra": "単純線形寄与",
    "Full conditional": "完全条件付き",
    "Grouped (full conditional)": "グループ化（完全条件付き）",
    "Correlation credit; no explicit shock": "相関クレジット（明示ショックなし）",
    "As-of date": "基準日",
    "Reset to latest close": "直近終値に戻す",
    "Backdated mode": "過去日付（バックデート）モード",
    "Toggle display units": "表示単位を切替",
    "Show P&L as percentages": "P&Lをパーセント (%) で表示",
    "Show P&L in US dollars": "P&Lを米ドル ($) で表示",
    "Show P&L in Japanese yen (T-1 FX)": "P&Lを日本円 (¥ / T-1為替) で表示",
    "T-1 USD/JPY rate unavailable": "T-1 USD/JPY レートを取得できません",
    "Retry": "再試行",
    "Re-run scenario": "シナリオを再実行",
    "Pre-fill re-run": "再実行フォームに入力",
    "Request id copied.": "リクエストIDをコピーしました。",
    "Copy request id": "リクエストIDをコピー",
    "Run cancelled.": "実行をキャンセルしました。",
    "No driver moved this portfolio — the scenario applied no material shocks.":
      "このポートフォリオに影響する主要なファクターショックはありませんでした。",
    "Adjust factor shocks": "ファクターショックを調整",
    "Adjustment applied.": "ショック調整を適用しました。",
    "Reset all": "すべてリセット",
    "Recalculate": "再計算",
    "Applying…": "適用中…",
    "Apply prompt adjustment": "自然言語で調整を適用",
    "Tunable factors": "調整可能なファクター",
    "Keep or remove": "維持 / 除外",
    "Estimated total P&L": "試算合計 P&L",
    "Adjustment history": "調整履歴",
    "My Portfolio": "マイ・ポートフォリオ",
    "Close": "閉じる",
    "Expand": "拡大",
    "Collapse": "縮小",
    // Phase 59: Multi-Horizon Trajectory & Browser Local Library
    "Horizons": "ホライズン",
    "Go to Horizons": "ホライズンへ移動",
    "Save to browser": "ブラウザに保存",
    "Saved in browser": "ブラウザに保存済み",
    "Browser saved library": "ブラウザ保存ライブラリ",
    "Multi-horizon trajectory studio": "マルチホライズン推移スタジオ",
    "Multi-horizon macro stress": "マルチホライズン・マクロストレス",
    "Import JSON": "JSON読込",
    "Backup JSON": "JSONバックアップ",
    "Clear local": "ローカル全消去",
    "Portfolio path": "ポートフォリオ推移",
    "Benchmark": "ベンチマーク",
    "Group": "グループ",
    "Total P&L": "合計 P&L",
    "Delete": "削除",
    "All": "すべて",
    // Phase 61: LLM-first direct pricing & advisory coherence
    "Modeled factor P&L": "モデル化ファクターP&L",
    "3y-covariance completed reference": "3年共分散補完の参考P&L",
    "Fine-tune shocks": "ショック幅を微調整",
    "Thin analog evidence": "類似観測少",
    "Outside analog range": "類似レンジ外",
    "Synthesize coherent path (AI)": "AIで一貫した推移を再構成",
    // App shell & daily-review workbench labels (lazy-loaded with JA bundle)
    "Targeted stress on {ticker} exposure: sharp sector drawdown, higher volatility, and cross-asset repricing": "{ticker} を中心としたリスクオフ局面（株価下落・ボラティリティ急上昇・為替変動）",
    "nami — scenario explorer": "nami — シナリオ・エクスプローラー",
    "Saved to browser library.": "シナリオをこのブラウザに保存しました。",
    "View saved": "保存一覧を見る",
    "Select a saved portfolio before running.": "保存済みポートフォリオを選択してください。",
    "Go to Stress": "ストレスへ移動",
    "Go to Overview": "概要へ移動",
    "Go to Reports": "レポート・比較へ移動",
    "Open Ask Nami interactive analysis": "Ask Nami 対話型分析を開く",
    "Go to Risk & VaR": "リスク・VaRへ移動",
    "Go to Wealth": "家計資産プランニングへ移動",
    "Go to Portfolios & Library": "ポートフォリオ管理へ移動",
    "Custom Book": "カスタムブック",
    "Inputs changed. These results use the previous portfolio or valuation date. Run again to update.": "入力内容が変わりました。前回の結果を表示しています。再実行してください。",
    "Showing previous scenario — run to evaluate the updated prompt.": "前回のシナリオ結果を表示中です — 更新したシナリオを評価するには再実行してください。",
    "Recent session runs": "最近の実行結果",
    "Recent runs": "最近の実行",
    "Compare →": "比較する →",
    "Saved book": "保存ブック",
    "Overview": "概要",
    "Open Portfolios": "ポートフォリオ管理を開く",
    "Enter holdings or select a portfolio.": "銘柄を入力するか、ポートフォリオを選んでください。",
    "The free book analytics need weights — switch the custom editor to Weights.": "無料ポートフォリオ分析はウェイト指定が必要です。カスタム設定を「ウェイト」に切り替えてください。",
    "Unsaved custom share quantities cannot run 1W VaR directly. Save the book first, switch to Weights, or choose a saved portfolio/group.": "未保存のカスタム株数ブックは直接 VaR シミュレーションできません。保存するか、ウェイト表示または保存済みブックを選択してください。",
    "Enter holdings or select a portfolio first.": "銘柄を入力するか、ポートフォリオを選択してください。",
    "Dynamic Group": "動的グループ",
    "Risk & VaR": "リスク分析・VaR",
    "Wealth": "資産設計",
    "Custom-editor optimization uses weights — switch to Weights or select a saved MTM portfolio.": "カスタム編集の最適化はウェイト指定が必要です（保存済みMTMポートフォリオはそのまま最適化できます）。",
    "Enter portfolio weights or select a saved portfolio. For share quantities, save the portfolio and select it to use market values.": "ウェイトを入力するか、保存済みのポートフォリオを選んでください。株数の場合は保存後に選択すると時価で計算します。",
    "Reports & Comparison": "レポート・比較",
    "Stress": "ストレス分析",
    "Stress views": "ストレス分析モード",
    "Scenarios": "シナリオ分析",
    "Historical Replay": "過去の危機リプレイ",
    "Portfolios": "ポートフォリオ管理",
    "MTM NAV, daily change, coverage & holdings": "時価純資産・損益・集中度・カバー率",
    "Accounts, groups, tags, sync & saved library": "口座・グループ・タグ・照合・取引",
    "1W Monte Carlo VaR, risk drivers & What-If": "1週間VaR・リスク寄与・逆ストレス",
    "Risk": "リスク",
    "Stress scenarios, horizons & historical replay": "ストレス試算・時間軸・過去リプレイ",
    "Constrained optimization & executable trades": "制約付きリバランス最適化・株数試算",
    "Portfolio reports, side-by-side comparison & library": "レポート出力・シナリオ比較・保存履歴",
    "Reports": "レポート",
    "Household balance sheet, cash runway, goals & planning": "家計純資産・現金余力・目標資金・長期予測",
    "Model a market event": "市場イベントを試算",
    "Inspect holdings and replay past crises": "保有銘柄と過去の危機を分析",
    "Follow a scenario over time": "時間軸でシナリオを追う",
    "Compare two runs side by side": "2つの結果を比較",
    "Display currency": "表示通貨",
    "Display currency (all supported codes)": "表示通貨（9通貨対応）",
    "Active portfolio context": "アクティブコンテキスト",
    "Private": "プライベート",
    "Ask Nami interactive analysis": "Ask Nami 対話型ポートフォリオ分析",
    "Toggle Ask Nami interactive analysis": "Ask Nami 対話型分析を開く",
    "Hypothetical research · not advice": "仮説ストレス試算 · 投資助言ではありません",
    "More destinations": "その他の画面を開く",
    "More ▾": "その他 ▾",
    "Return to source": "元の画面へ戻る",
    "Clear focused exposure": "選択を解除"
  },
  factors: {
    SPY: { short: "米国大型株", full: "米国大型株" },
    ACWI: { short: "世界株式", full: "グローバル株式" },
    EFA: { short: "先進国株(除米)", full: "米国除く先進国株式" },
    EWJ: { short: "日本株", full: "日本株 (EWJ)" },
    XLK: { short: "米テクノロジー", full: "米国テクノロジー" },
    XLF: { short: "米金融", full: "米国金融" },
    XLE: { short: "米エネルギー", full: "米国エネルギー" },
    XLV: { short: "米ヘルスケア", full: "米国ヘルスケア" },
    XLI: { short: "米資本財", full: "米国資本財" },
    XLY: { short: "米一般消費財", full: "米国一般消費財" },
    XLP: { short: "米生活必需品", full: "米国生活必需品" },
    XLU: { short: "米公益", full: "米国公益事業" },
    XLB: { short: "米素材", full: "米国素材" },
    XLRE: { short: "米不動産", full: "米国不動産" },
    XLC: { short: "米通信サービス", full: "米国コミュニケーション" },
    MTUM: { short: "モメンタム", full: "モメンタム株" },
    QUAL: { short: "クオリティ", full: "クオリティ株" },
    VLUE: { short: "バリュー", full: "バリュー株" },
    SIZE: { short: "小型株", full: "小型株ティルト" },
    USMV: { short: "低ボラティリティ", full: "低ボラティリティ株" },
    TNX: { short: "米10年債利回り", full: "米国10年債利回り" },
    DXY: { short: "米ドル指数", full: "米ドル指数" },
    USDJPY: { short: "ドル円", full: "米ドル/円為替" },
    VIX: { short: "株式ボラティリティ", full: "株式ボラティリティ" },
    OIL: { short: "原油価格", full: "原油価格" },
    HYG: { short: "ハイイールド債", full: "ハイイールド債券" },
    GLD: { short: "金 (ゴールド)", full: "金（ゴールド）" },
    SHY: { short: "短期米国債", full: "短期米国債" }
  },
  samples: {
    ai_capex_unwind: {
      name: "AI投資失速・バリュエーション調整",
      text: "ハイパースケーラーのAIインフラ投資が収益化未達を受けて急減速し、循環取引への懸念が浮上。高PERのテック・クラウド・半導体株が急落し、ディフェンシブ銘柄へ資金が逃避する。"
    },
    sovereign_yield_shock: {
      name: "財政懸念・長期金利急騰ショック",
      text: "巨額の財政赤字と欧米国債入札の不調から長期金利のタームプレミアムが急上昇。デュレーションの長いグロース株、不動産、高レバレッジ銘柄に強い売り圧力がかかる。"
    },
    china_tariffs: {
      name: "対中関税・貿易分断の激化",
      text: "米国が中国からの輸入品に60%の包括関税を発表し報復的な輸出規制が拡大。長期化する貿易分断によりグローバルなテック供給網が混乱し、半導体および輸出関連株が最も大きな打撃を受ける。"
    },
    energy_geopolitical_shock: {
      name: "地政学リスク・原油供給ショック",
      text: "地政学紛争の激化により主要エネルギー輸送路が寸断され原油価格が急騰、インフレ期待が再燃する。エネルギー株が上昇する一方、航空・資本財・一般消費財が大きく下落する。"
    },
    private_credit_spillover: {
      name: "プライベートクレジット・NBFI流動性逼迫",
      text: "高金利のリファイナンス負担によりノンバンク金融機関やプライベートクレジット・ファンドで解約制限と評価損が発生。ハイイールド債スプレッドが急拡大し、金融株と小型株へ波及する。"
    },
    sticky_inflation_hike: {
      name: "粘着インフレ・中銀の再利上げ懸念",
      text: "コアインフレが中銀目標を上回って再加速し、FRBとECBが利下げを停止して再利上げを示唆。過剰流動性が収縮し、債券利回り上昇とともに株式マルチプルが圧縮される。"
    },
    yen_carry_unwind: {
      name: "日銀利上げ・円キャリー巻き戻し",
      text: "日本銀行のサプライズ利上げを契機に、世界的な円調達キャリートレードの巻き戻しが発生。急激な円高とともにレバレッジ解消売りが広がり、日本の輸出関連株が大きく下落する。"
    },
    banking_stress: {
      name: "米地銀・金融セクター不安",
      text: "米国の中堅銀行複数行が相次いで破綻し預金流出が拡大。FRBが緊急流動性供給で介入する中、金融セクターに強い売り圧力がかかる。"
    },
    covid_pandemic: {
      name: "パンデミック急拡大ショック",
      text: "世界的なパンデミックが突如再拡大し、主要経済圏で30日間のロックダウンが実施され、全資産クラスでリスクオフの投げ売りが発生する。"
    }
  },
  portfolios: {
    msci_world: {
      name: "MSCI ワールド（先進国大型株プロキシ）",
      description: "先進国大型株（米国および米国上場ADR）の時価総額加重ポートフォリオ"
    },
    us_tech_growth: {
      name: "米国テック・グロース",
      description: "大型テクノロジー・半導体銘柄の時価総額加重ポートフォリオ"
    },
    defensive_mix: {
      name: "ディフェンシブ構成",
      description: "生活必需品・公益・ヘルスケア大型株の時価総額加重ポートフォリオ"
    },
    japan_equity: {
      name: "日本株大型（.T 銘柄）",
      description: "日本を代表する大型株の時価総額加重ポートフォリオ（東証上場 .T 銘柄）"
    }
  },
  tags: {
    "trade-war": "貿易摩擦",
    pandemic: "パンデミック",
    inflation: "インフレ",
    geopolitical: "地政学",
    banking: "銀行・金融",
    energy: "エネルギー",
    "central-bank": "中央銀行",
    currency: "為替",
    technology: "テクノロジー",
    volatility: "ボラティリティ",
    credit: "クレジット",
    disaster: "災害",
    "multi-horizon": "マルチホライズン",
    sandbox: "サンドボックス",
    merged: "シナリオ統合",
    llm: "LLM生成"
  },
  events: {
    "bnp-paribas-credit-2007": "パリバ・ショック（初期信用収縮・2007）",
    "lehman-gfc-2008": "リーマン・ショック / 金融危機急性期（2008）",
    "gfc-trough-recovery-2009": "金融危機の底打ち・初期反発（2009）",
    "euro-crisis-2010": "ギリシャ支援要請 / 欧州債務危機（2010）",
    "us-downgrade-2011": "米国債務上限危機・S&P格下げ（2011）",
    "taper-tantrum-2013": "FRBテーパー・タントラム（2013）",
    "oil-crash-2014": "サウジ・ロシア原油価格急落（2014）",
    "china-deval-2015": "人民元切り下げ・チャイナショック（2015）",
    "brexit-2016": "英国EU離脱（ブレグジット）国民投票（2016）",
    "q4-trade-war-2018": "2018年Q4 米中貿易戦争・リスクオフ",
    "covid-crash-2020": "コロナ・ショック急落（2020）",
    "covid-liquidity-2020": "FRB無制限QE・コロナ急回復（2020）",
    "inflation-ukraine-2022": "粘着インフレ・ウクライナ侵攻（2022）",
    "uk-gilt-crisis-2022": "英国ミニ予算・ギルト債危機（2022）",
    "svb-banking-2023": "SVB破綻・クレディスイス救済（2023）",
    "yen-carry-unwind-2024": "日銀利上げ・円キャリー巻き戻し（2024）",
    "us-tariffs-2025": "米国関税引き上げ加速（2025）",
    "dotcom-crash-2000": "ITバブル崩壊初期（2000）",
    "nine-eleven-2001": "米国同時多発テロ（2001）",
    "corporate-scandals-2002": "エンロン・ワールドコム会計不信（2002）",
    "shanghai-correction-2007": "上海株急落のグローバル波及（2007）",
    "japan-earthquake-2011": "東日本大震災・原発危機（2011）",
    "swiss-franc-unpeg-2015": "スイスフラン上限撤廃ショック（2015）",
    "volmageddon-2018": "VIXショック（ボルマゲドン・2018）",
    "trade-war-reescalation-2019": "米中貿易摩擦の再激化（2019）",
    "vaccine-rotation-2020": "ワクチン発表・大幅ローテーション（2020）",
    "rates-tantrum-2021": "2021年2–3月 米金利急騰タントラム",
    "evergrande-2021": "中国恒大集団の信用不安（2021）",
    "higher-for-longer-2023": "高金利長期化（Higher-for-Longer）調整（2023）",
    "fed-pivot-rally-2023": "FRBピボット全面高ラリー（2023）",
    "ai-capex-shock-2025": "DeepSeek AI設備投資ショック（2025）"
  },
  sectors: {
    Technology: "テクノロジー",
    "Financial Services": "金融",
    Financials: "金融",
    Healthcare: "ヘルスケア",
    "Health Care": "ヘルスケア",
    "Consumer Cyclical": "一般消費財",
    "Consumer Discretionary": "一般消費財",
    "Communication Services": "コミュニケーション",
    Industrials: "資本財",
    "Consumer Defensive": "生活必需品",
    "Consumer Staples": "生活必需品",
    Energy: "エネルギー",
    Utilities: "公益事業",
    "Basic Materials": "素材",
    Materials: "素材",
    "Real Estate": "不動産",
    Cash: "キャッシュ",
    Unknown: "不明・未分類"
  },
  countries: {
    "United States": "米国",
    Japan: "日本",
    "United Kingdom": "英国",
    Switzerland: "スイス",
    France: "フランス",
    Germany: "ドイツ",
    Netherlands: "オランダ",
    Canada: "カナダ",
    Australia: "オーストラリア",
    Denmark: "デンマーク",
    Ireland: "アイルランド",
    Spain: "スペイン",
    Sweden: "スウェーデン",
    Italy: "イタリア",
    China: "中国",
    Taiwan: "台湾",
    "South Korea": "韓国",
    "Hong Kong": "香港",
    Singapore: "シンガポール",
    Unknown: "不明・未分類"
  },
  groups: {
    Market: "市場",
    Sector: "セクター",
    Style: "スタイル",
    Macro: "マクロ",
    "Single name": "個別銘柄",
    "Company-specific": "個別銘柄",
    market: "市場",
    sector: "セクター",
    style: "スタイル",
    macro: "マクロ"
  },
  evidenceKeys: {
    analog_count: "類似件数",
    envelope_mean: "エンベロープ平均",
    shock: "ショック幅",
    material: "主要ショック数",
    unbanded: "類似3件未満のショック数",
    correlation: "相関係数",
    factor_contribution: "ファクター寄与",
    periphery_contribution: "個別銘柄寄与",
    ticker: "銘柄",
    r2: "決定係数 R²",
    n_obs: "観測週数",
    p_eff: "有効パラメータ数",
    obs_per_param: "観測数/パラメータ",
    modeled_return: "モデル化騰落率",
    weight: "構成比",
    conditional_contribution: "条件付き相関寄与",
    scenario_total_pnl: "シナリオ合計P&L",
    replay_min_pnl: "リプレイ最小",
    replay_max_pnl: "リプレイ最大",
    direction: "乖離方向",
    mahalanobis_d: "マハラノビス距離",
    dof: "自由度",
    horizon_weeks: "想定週数",
    max_cond_z: "最大条件付きz値",
    proposed_shock: "想定ショック",
    implied_shock: "共分散推計",
    chi2_tail_prob: "χ²裾確率",
    student_t_tail_prob: "t₅裾確率",
    tail_model: "裾分布モデル",
    z_idio: "固有ボラz値",
    idio_vol_weekly: "週次固有ボラ",
    episode_idio_vol: "期間固有ボラ",
    horizon_idio_vol: "期間固有ボラ",
    acwi_shock: "ACWIショック",
    spy_shock: "SPYショック",
    efa_shock: "EFAショック",
    implied_em: "暗黙の新興国リターン",
    horizon: "期間",
    mahalanobis_distance: "マハラノビス距離",
    max_conditional_z: "最大条件付きz値",
    limited_liability_floor_delta: "有限責任フロア調整"
  },
  formatDiagnostic: formatDiagnosticJa,
  glossary: {
    singleNameNoise: {
      term: "個別銘柄ノイズ (±1σ)",
      plain: "市場全体のファクターでは説明しきれない、個別銘柄独自の値動きによる振れ幅の目安です。",
      detail:
        "ファクターモデル推定値の周囲における ±1σ 固有リスク分散（ポートフォリオ残差の実証共分散から算出し、履歴重複が不足する場合は対角近似へフォールバック。類似イベント期間中央値へスケーリング）。時間独立仮定の下での分散フロアであり、シナリオ全体の信頼区間ではありません。"
    },
    historicalEvents: {
      term: "過去類似イベント",
      plain: "今回のシナリオと市場メカニズムが近い過去のストレス局面。実績変動がショック幅の上下限を規定します。",
      detail: "各選定イベントの実現ファクター変動から実証エンベロープ（平均・p10・p90・min・max）を算出します。"
    },
    rSquaredAdj: {
      term: "自由度調整済み R²",
      plain: "この銘柄の週次リターンを28ファクターがどれだけ説明できているかの指標です（高いほど説明力が高い）。",
      detail: "標準化リッジ回帰の有効自由度 p_eff を用いた調整済み決定係数。説明力が極めて低い場合は負値になり得ます。"
    },
    idioVolWeekly: {
      term: "週次固有ボラティリティ",
      plain: "ファクターで説明されない、この銘柄特有の標準的な週次振れ幅です。",
      detail: "回帰残差の週次標準偏差（年率換算前・自由度補正済み）。"
    },
    scenarioMove: {
      term: "想定変動（ショック幅）",
      plain: "シナリオが各市場ドライバーに与える変動幅（ポートフォリオに依存しない共通値）。白抜き丸は過去類似局面での実績です。",
      detail:
        "エピソード全体の累積変化（ETFは単純リターン、TNXは利回り変化幅bps、VIX/OIL/DXY/USDJPYは対数変化）。網掛け帯域は観測件数3件以上のときの典型レンジ p10–p90（上限下限はmin–max）。各行はファクター固有スケールで描画されます。"
    },
    pnlEffect: {
      term: "損益への影響",
      plain: "そのドライバーの変動が保有構成を通じてポートフォリオ損益へ与えた寄与。全行共通スケールで長さを直接比較できます。",
      detail:
        "明示ショック条件付きShapley寄与度。合計はファクター由来P&Lに厳密一致し、未ショックファクターは常に0です。個別銘柄行は ウェイト × 個別ショック です。",
      naiveDetail:
        "条件付きShapleyが利用できないため、単純代数（露出 × ショック）を表示しています。"
    },
    portfolioBeta: {
      term: "ポートフォリオ・ベータ",
      plain: "各ファクターが1%動いたときにこのポートフォリオがどれだけ動くかの感応度です。",
      detail: "Σ ウェイト × ベータ。シナリオ実行時に各ファクターショックに乗じられる係数そのものです。"
    }
  }
};
