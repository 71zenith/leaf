# Picker and float are sibling slots

The **picker** and the **float** remain two separate optional slots on `AppState` rather than variants of one overlay enum. The `Esc` ladder interleaves them — unwinding a focused **float** before closing a search **picker** is a real sequence — and keeping them distinct avoids encoding that order in enum variant matching and state transitions.

**Considered Options**: a single merged overlay enum with **picker** and **float** variants. Rejected because every operation caring about only one slot would have to match around the other, obscuring that both can be open at once.
