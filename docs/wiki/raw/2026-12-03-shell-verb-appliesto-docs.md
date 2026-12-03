# Static shell verbs with AppliesTo: documentation excerpts

Retrieved 2026-12-03 from learn.microsoft.com for the Explorer context menu (step 0). Quotes are
verbatim; notes in square brackets are mine.

## "Creating Shortcut Menu Handlers"

https://learn.microsoft.com/en-us/windows/win32/shell/context-menu-handlers (page updated
2025-07-03)

- Section "Getting Dynamic Behavior for Static Verbs by Using Advanced Query Syntax":
  "Advanced Query Syntax (AQS) can express a condition that will be evaluated using properties
  from the item that the verb is being instantiated for. This system works only with fast
  properties. These are properties that the Shell data source reports as fast by not returning
  SHCOLSTATE_SLOW from IShellFolder2::GetDefaultColumnState."
- "Windows 7 and later support canonical values that avoid problems on localized builds."
- "The AppliesTo value controls whether the verb is displayed or hidden."
- Example from the system: "AppliesTo = System.Volume.BitlockerProtection:=2".
- MultiSelectModel: "Specify Single for verbs that support only a single selection." "If the
  MultiSelectModel value is not specified, it is inferred from the type of verb implementation
  you have chosen. For COM-based methods (such as DropTarget and ExecuteCommand) Player is
  assumed, and for the other methods Document is assumed." Limits when the selection is larger
  than the model allows ("the verb fails to appear"): Legacy 15 items (Document), 100 items
  (Player); COM 15 items (Document), no limit (Player).
- Verb display text: "Each of these subkeys must have a REG_SZ value set to the verb's display
  string (localized string)." "For noncanonical verbs, if you omit the display string, the verb
  string is displayed."

## "Using Advanced Query Syntax programmatically"

https://learn.microsoft.com/en-us/windows/win32/search/-search-3x-advancedquerysyntax (page
updated 2025-10-03)

- "AQS is not case sensitive, with the exception of AND, OR, and NOT, which must be in all
  uppercase."
- "If a query has two or more uses of AND or OR, they will bind from left to right, regardless
  of whether it is AND or OR." [So a condition of several folders needs parentheses around
  each folder's part.]
- "For the programmatic use of AQS, we recommend that you always have an explicit operator."
- "When coding queries in applications running on Windows 7 and later, you must use canonical
  syntax to programmatically generate AQS queries."
- Operator table: "COP_EQUAL | = | System.FileExtension:=".txt" | The value is the string
  ".txt"." and "COP_VALUE_STARTSWITH | ~< | System.FileName:~<"C++ Primer" | Finds items where
  the file name begins with the characters "C++ Primer"."
- "For a string property, the COP_WORD_STARTSWITH $< operator is assumed" when no operator is
  given.

## System.ItemPathDisplay

https://learn.microsoft.com/en-us/windows/win32/properties/props-system-itempathdisplay (seen
in search results only, page not fetched): the user-friendly display path of the item, a string,
PKEY_ItemPathDisplay (formatID E3E0584C-B788-4A5A-BB20-7F5A44C9ACDD, propID 7).

## Not found

No page I read says whether `System.ItemPathDisplay` counts as a fast property for the file
system folder, how long an AppliesTo value may be, or how a quote inside a quoted AQS value is
escaped.
