interface SparklineProps {
  id: string;
  label: string;
  value: string;
  sub: string;
  accent: string;
  data: number[];
  unit?: string;
}

export function Sparkline({ id, label, value, sub, accent, data, unit }: SparklineProps) {
  const width = 260;
  const height = 72;
  const padX = 2;
  const padY = 8;
  const series = data.length > 0 ? data : [0];
  const minValue = Math.min(...series);
  const maxValue = Math.max(...series);
  const span = maxValue - minValue;
  const yFor = (value: number): number => {
    if (span === 0) {
      return height / 2;
    }
    const ratio = (value - minValue) / span;
    return height - padY - ratio * (height - padY * 2);
  };
  const xFor = (index: number): number => {
    if (series.length === 1) {
      return width - padX;
    }
    return padX + (index / (series.length - 1)) * (width - padX * 2);
  };
  const points = series.map((value, index) => `${xFor(index).toFixed(2)},${yFor(value).toFixed(2)}`);
  const linePath = `M ${points.join(" L ")}`;
  const firstX = xFor(0);
  const lastX = xFor(series.length - 1);
  const baseline = height - padY;
  const areaPath = `M ${firstX.toFixed(2)},${baseline} L ${points.join(" L ")} L ${lastX.toFixed(2)},${baseline} Z`;
  const lastValue = series[series.length - 1] ?? 0;
  const lastY = yFor(lastValue);
  const gradientId = `spark-${id}`;

  return (
    <div className="chart-card">
      <div className="chart-head">
        <div>
          <div className="micro-label">{label}</div>
          <div className="chart-value-row">
            <span className="chart-value" style={{ color: accent }}>
              {value}
            </span>
            {unit && <span className="chart-unit">{unit}</span>}
          </div>
        </div>
        <span className="chart-sub">{sub}</span>
      </div>
      <svg className="chart-svg" viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none">
        <defs>
          <linearGradient id={gradientId} x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor={accent} stopOpacity="0.34" />
            <stop offset="100%" stopColor={accent} stopOpacity="0.01" />
          </linearGradient>
        </defs>
        <line x1="0" y1={baseline} x2={width} y2={baseline} stroke="#1e2a3d" strokeWidth="1" />
        <line
          x1="0"
          y1={padY}
          x2={width}
          y2={padY}
          stroke="#172235"
          strokeWidth="1"
          strokeDasharray="2 5"
        />
        <path d={areaPath} fill={`url(#${gradientId})`} />
        <path
          d={linePath}
          fill="none"
          stroke={accent}
          strokeWidth="1.8"
          strokeLinejoin="round"
          strokeLinecap="round"
        />
        <circle cx={lastX} cy={lastY} r="3.2" fill={accent} />
        <circle cx={lastX} cy={lastY} r="6" fill={accent} opacity="0.18" />
      </svg>
    </div>
  );
}
