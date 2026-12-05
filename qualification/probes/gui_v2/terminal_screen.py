"""ANSI screen reconstruction shared by the graph and CLI/TUI witnesses."""
def terminal_lines(text, width=220, height=60):
    # Ratatui emits cursor moves between styled pieces of one row. Reconstruct
    # the fixed-size screen; looking for name and revision in the raw stream
    # would falsely separate a single row into multiple fragments.
    grid = [[' '] * width for _ in range(height)]
    x = y = 0
    mode = 'normal'
    csi = ''
    for c in text:
        if mode == 'esc':
            mode = 'csi' if c == '[' else ('osc' if c == ']' else 'normal')
            csi = ''
            continue
        if mode == 'osc':
            if c == '\x07': mode = 'normal'
            elif c == '\x1b': mode = 'osc_esc'
            continue
        if mode == 'osc_esc':
            mode = 'normal' if c == '\\' else 'osc'
            continue
        if mode == 'csi':
            if '@' <= c <= '~':
                a = [int(v) if v.isdigit() else 0 for v in csi.lstrip('?').split(';')]
                n = a[0] or 1
                if c in 'Hf':
                    y = min(height - 1, n - 1)
                    x = min(width - 1, ((a[1] if len(a) > 1 else 0) or 1) - 1)
                elif c == 'A': y = max(0, y - n)
                elif c == 'B': y = min(height - 1, y + n)
                elif c == 'C': x = min(width - 1, x + n)
                elif c == 'D': x = max(0, x - n)
                elif c == 'G': x = min(width - 1, n - 1)
                elif c == 'd': y = min(height - 1, n - 1)
                elif c == 'J' and a[0] in (2, 3): grid = [[' '] * width for _ in range(height)]
                elif c == 'K':
                    start, end = ((0, width) if a[0] == 2 else
                                  ((0, x + 1) if a[0] == 1 else (x, width)))
                    for j in range(start, end): grid[y][j] = ' '
                mode = 'normal'
            else:
                csi += c
            continue
        if c == '\x1b': mode = 'esc'
        elif c == '\r': x = 0
        elif c == '\n': y = min(height - 1, y + 1)
        elif c == '\b': x = max(0, x - 1)
        elif c >= ' ' and c != '\x7f':
            grid[y][x] = c
            x = min(width - 1, x + 1)
    return [''.join(row).strip() for row in grid]
