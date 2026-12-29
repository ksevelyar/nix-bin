## Documentation
* Requirements must not include implementation details.
* User scnearios should be concrete and testable.

## Style
* prefer functional style
* functions should start from verbs, unless tests or traits
* rust edition is 2024, no mod.rs allowed

## Tests
* Only feature tests allowed
* Every feature test corresponds to one user scenario and vice versa.
* Name every feature test after its user scenario in snake case, omitting articles. `A user creates a chain` becomes `user_creates_chain`.
