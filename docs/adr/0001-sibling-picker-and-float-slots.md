# Picker and float are sibling slots

The picker and the float remain two separate optional slots on **AppState** rather than variants of one overlay enum. The **Esc** ladder interleaves them — unwinding a focused float before closing a search picker is a real sequence — and keeping them distinct avoids encoding that order in enum variant matching and state transitions.

**Considered Options**: a single merged overlay enum with picker and float variants. Rejected because it forces every operation that only cares about one slot to match around the other, and it obscures the fact that both can be open at once.
