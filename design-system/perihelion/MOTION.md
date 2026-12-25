# Redesign acceptance: motion

Motion is part of the definition of done for every redesigned interaction, not
a final decoration pass. Animate the change the user needs to track. Typing,
pointer movement, drag handles, terminal output and streamed tokens must keep
up with input; do not animate these on a delay.

| Packet | Exercise in a real window | Accept when |
| --- | --- | --- |
| Transcript navigation (this change) | Click an older prompt, then a newer one mid-flight; wheel while moving; switch chats; repeat while streaming. Try folded traces and a long, uneven transcript. | Marker and bottom navigation use one cubic ease-out (280 ms). Only the latest command wins; the requested prompt lands at the top or the natural bottom limit. Reading history stays independent of new output. |
| Clickable desktop icons (shared button implemented) | Press toolbar, sidebar, composer, terminal, inspector and settings icon controls; also use Enter/Space, cancel by dragging off, and try disabled controls. | One shared press/release treatment gives immediate feedback once; release outside cancels without firing, disabled does not animate, hit boxes and focus rings stay fixed. Static glyphs and status icons are not fake buttons. |
| Workspace navigation (shell panels implemented) | Switch Chat / Board / Review / Settings / Devices. Toggle sidebar, side chat, split pane and bottom terminal. Reverse before a transition finishes. | Reveal/collapse identifies which region changed, without sliding the whole desktop around; repeated shortcuts land on the latest state. Preserve focus, scroll, and selection. |
| Menus and overlays (app-owned entry and dialogs implemented) | Open the command palette, model picker, context menu, marker preview and permission dialog by pointer and keyboard; dismiss with Escape or click outside. | Open and close have matching, short feedback. No click-through, delayed keyboard input, stranded focus, or invisible element intercepting a click. |
| Chat actions and status (notices and permission implemented) | Send, stop, queue, expand/fold a trace, bookmark, copy, retry and dismiss a notice. Exercise success, working, empty and error states. | The action gets immediate meaningful feedback; state changes animate once, not once per token/render. Text, icon or label still communicates the result without motion or color. |
| Accessibility and performance | Repeat each packet with reduced motion on, rapid alternating input, large histories, and panels resized. Verify the OS preference reaches GPUI. macOS reads and observes the system setting; non-macOS OS bridges remain separate. | Skip spatial travel and decorative loops when reduced; destination and focus are unchanged. No background animation while idle, no full-history traversal/layout to draw a frame, no new input backlog. |

**Shared primitives.** Perihelion's `motion::Button` delegates focus, actions,
hit testing, hover and held styles to GPUI Kit. Completed pointer, touch or
keyboard activation pulses the icon in place; text-only buttons get a subtle
fade. Kit dropdown triggers pulse when their open state changes to open.
Workspace navigation, sidebar, bottom terminal, chat split and Files/Side
dock share a 150 ms entrance fade. On closure the panes are gone immediately:
a brief non-interactive highlight marks the old seam. Navigation and layout
are not delayed, and resizing still uses native splitters. The command palette
fades in and leaves an inert scrim on exit; focus goes back immediately.
The model picker, slash/file suggestions and marker previews reveal without
moving hit targets. Model dismissal leaves only a painted edge. Confirmation
alerts use GPUI Kit's own stationary fade and exit, with its focus trap and
immediate logical dismissal intact. New notices and permission requests fade
once per identity; virtualizing the transcript cannot replay a request.
The separately composited Browser dock skips these effects, as do all surfaces
when GPUI's Reduce Motion flag is set. Loading spinners keep their existing policy.

Transcript trace, memory and handoff disclosures use shared buttons with
keyboard activation and expanded state. The Review layout group and composer’s
Send / Starting / Stop states acknowledge changes without reanimating on tokens.
Stop requested is not a claim that the agent has already stopped. Completed
replies copy their original Markdown using Kit’s checkmark; Edit and retry
restores the failed prompt to an empty composer without submitting or rewinding.

**Control QA:** macOS native offscreen window, synthetic project and bundled
offline agent: exercised trace disclosure, draft protection, Send and Stop;
verified persisted run outcomes. GPUI window tests cover drag-off, pointer and
keyboard activation, clipboard content, and the same controls with Reduce
Motion set in GPUI. This does not verify every third-party agent.

Still to do: other app-owned custom affordances, context/submenu surfaces
whose lifecycle is owned by Kit, and remaining notification feedback. Marker and suggestion popups dismiss immediately; no invisible
surface lingers. The native Browser dock and the Linux/Windows OS preference
bridges need platform QA.

On macOS, startup reads AppKit’s accessibility display preference before
opening a window. A display-options notification refreshes GPUI only when the
value changes; there is no polling or write to System Settings. Existing GPUI
consumers share that one flag.
Use GPUI animation primitives (`Animation` / `with_animation`) for these
packets and keep virtual-list navigation in its existing controller. Reuse Kit
transitions when present; do not layer competing loops on the same control.

For each remaining packet, capture one normal and one reduced-motion run and
record the platform, input method, and any cases not verified. Keep follow-up
changes scoped to one surface; do not infer app-wide sign-off from one packet.
