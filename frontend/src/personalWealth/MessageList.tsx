export function MessageList({ messages }: { messages: string[] }) {
  if (messages.length === 0) return null;
  return (
    <ul className="wm-kpi-sub pw-message-list" role="note">
      {[...new Set(messages)].map((message) => (
        <li key={message}>{message}</li>
      ))}
    </ul>
  );
}
