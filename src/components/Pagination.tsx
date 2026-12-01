interface PaginationProps {
  page: number;
  pageSize: number;
  total: number;
  label: string;
  onPage: (page: number) => void;
}

export default function Pagination({ page, pageSize, total, label, onPage }: PaginationProps) {
  const pages = Math.max(1, Math.ceil(total / pageSize));
  if (pages === 1) return null;
  return (
    <nav className="pagination" aria-label={`${label} pages`}>
      <button className="command-button" disabled={page === 0} onClick={() => onPage(page - 1)}
        aria-label={`Previous ${label} page`}>Previous</button>
      <span>Page {page + 1} of {pages} · {total} {label}</span>
      <button className="command-button" disabled={page >= pages - 1} onClick={() => onPage(page + 1)}
        aria-label={`Next ${label} page`}>Next</button>
    </nav>
  );
}
