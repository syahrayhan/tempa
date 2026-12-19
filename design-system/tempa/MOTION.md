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
| Menus and overlays (palette implemented) | Open the command palette, model picker, context menu, marker preview and permission dialog by pointer and keyboard; dismiss with Escape or click outside. | Open and close have matching, short feedback. No click-through, delayed keyboard input, stranded focus, or invisible element intercepting a click. |
| Chat actions and status | Send, stop, queue, expand/fold a trace, bookmark, copy, retry and dismiss a notice. Exercise success, working, empty and error states. | The action gets immediate meaningful feedback; state changes animate once, not once per token/render. Text, icon or label still communicates the result without motion or color. |
| Accessibility and performance | Repeat each packet with reduced motion on, rapid alternating input, large histories, and panels resized. Verify the OS preference reaches GPUI on each supported platform; add that bridge where missing (the transcript consumes GPUI’s flag). | Skip spatial travel and decorative loops when reduced; destination and focus are unchanged. No background animation while idle, no full-history traversal/layout to draw a frame, no new input backlog. |

**Shared primitives.** Tempa's `motion::Button` delegates focus, actions,
hit testing, hover and held styles to GPUI Kit. Completed pointer, touch or
keyboard activation pulses the icon in place; text-only buttons get a subtle
fade. Kit dropdown triggers pulse when their open state changes to open.
Workspace navigation, sidebar, bottom terminal, chat split and Files/Side
dock share a 150 ms entrance fade. On closure the panes are gone immediately:
a brief non-interactive highlight marks the old seam. Navigation and layout
are not delayed, and resizing still uses native splitters. The command palette
fades in and leaves an inert scrim on exit; focus goes back immediately.
The separately composited Browser dock skips these effects, as do all surfaces
when GPUI's Reduce Motion flag is set. Leave status glyphs and loading icons alone.

Still to do: custom clickable `div` + `Icon` affordances (such as transcript
actions built without Button), compound Kit controls, remaining overlays
(context menus, marker preview and permission dialogs), and status/notification
transitions. The native Browser dock and OS preference bridging need platform QA.
Use GPUI animation primitives (`Animation` / `with_animation`) for these
packets and keep virtual-list navigation in its existing controller. Reuse Kit
transitions when present; do not layer competing loops on the same control.

For each remaining packet, capture one normal and one reduced-motion run and
record the platform, input method, and any cases not verified. Keep follow-up
changes scoped to one surface; do not infer app-wide sign-off from one packet.
