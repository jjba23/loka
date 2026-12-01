;; loka -- a lock screen and session authenticator written in Rust, GTK4 and
;; GNU Guile Scheme
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

;;; Commentary:
;;
;; The lock screen's own settings language.
;;
;; A lock screen reads its own configuration; it does not ask a shell to
;; evaluate one for it.  A settings file is Scheme that imports this module and
;; says how the lock should look:
;;
;;   (use-modules (loka config))
;;
;;   (loka! #:message "Locked"
;;          #:prompt "Enter the passphrase"
;;          #:background "rgba(7, 9, 13, 0.85)"
;;          #:background-image "~/Pictures/wall.png"
;;          #:background-blur 40
;;          #:background-dim 25
;;          #:surface 'frosted
;;          #:panel "rgba(18, 22, 29, 0.62)"
;;          #:panel-radius 26
;;          #:accent "#8ab4f8"
;;          #:clock-format "%H:%M:%S"
;;          #:clock-size 88
;;          #:music #t
;;          #:weather #t
;;          #:weather-location "Oslo"
;;          #:battery #t)
;;
;; `loka!' changes only the options it names and answers the settings it
;; resolved; `loka-settings' is the accessor the Rust reader asks for.  Both
;; return the alist `(loka theme)' builds, so this page is a language over the
;; theme rather than a second copy of it: no key is added here that
;; `scheme/loka/theme.scm' cannot name, the defaults stay in that module, and an
;; option this page does not describe is ignored rather than refused.
;;
;; Every option is `#f' when unset, which means "keep the default"; the keys a
;; settings file may name are the ones `(loka theme)' documents:
;;
;;   message              the line a monitor that is not the primary one shows
;;                        (the theme calls it `locked-message')
;;   prompt               the line above the password entry
;;   background           the colour behind every monitor's surface
;;   background-image     a wallpaper path; `~' is expanded
;;   background-video     a video or animated GIF path; played muted and looped
;;                        (`~' is expanded); takes precedence over the image
;;   background-blur      how strongly the wallpaper is blurred, in pixels
;;                        (video uses a GSK blur node; 0 is sharp)
;;   surface              frosted, solid or ghost; explicit colours always win
;;   background-dim       a black veil over the wallpaper, in percent
;;   background-fit       cover, contain, fill or scale-down
;;   gradient-start       the first colour of a diagonal gradient, or ""
;;   gradient-end         the second colour of that gradient, or ""
;;   panel                any CSS colour, alpha included, of the centred panel
;;   panel-border         the panel's border colour
;;   panel-border-width   the panel's border width, in pixels
;;   panel-shadow         whether the panel carries a soft drop shadow
;;   panel-halign         start, center or end
;;   panel-valign         start, center or end
;;   panel-margin         space from the edge when the panel is not centred
;;   foreground           the clock, date, prompt and message colour
;;   accent               focus rings and hover states
;;   error-color          "Incorrect password." and the other refusals
;;   font-family          an optional family for every piece of text
;;   clock-format         a strftime(3) format for the clock
;;   date-format          a strftime(3) format for the date
;;   clock-size           clock font size, in pixels
;;   date-size            date font size, in pixels
;;   clock-weight         the clock's font weight, 100 to 900
;;   panel-radius         panel corner radius, in pixels
;;   panel-padding        space inside the panel, in pixels
;;   entry-width          the password entry's minimum width, in pixels
;;   entry-placeholder    a line shown while the password field is empty
;;   entry-radius         the password entry's corner radius, in pixels
;;   entry-background     the password entry's fill
;;   entry-border         the password entry's border colour
;;   show-date            whether the date under the clock is drawn
;;   show-prompt          whether the prompt above the field is drawn
;;   show-unlock-button   whether the Unlock button is drawn
;;   fade-in              whether the lock fades in
;;   fade-ms              how long that fade lasts, in milliseconds
;;   hide-cursor          whether the pointer is hidden while locked
;;   widget-background    the fill of a mini widget's frosted card
;;   widget-border        the border of a mini widget's card
;;   widget-radius        a mini widget's corner radius, in pixels
;;   widget-padding       space inside a mini widget, in pixels
;;   widget-margin        space between a widget and the screen edge
;;   widget-size          the base text size of a mini widget
;;   music                whether the MPRIS music card is drawn
;;   music-position       top-left, top-center, top-right, bottom-left,
;;                        bottom-center or bottom-right
;;   music-art            whether the current track's album art is drawn
;;   music-controls       whether previous/play-pause/next are drawn
;;   weather              whether the weather card is drawn
;;   weather-position     a corner, as music-position
;;   weather-location     the place the weather service is asked about
;;   weather-units        metric (or celsius) and imperial (or fahrenheit)
;;   weather-refresh      how often the weather is refreshed, in seconds
;;   battery              whether the battery card is drawn
;;   battery-position     a corner, as music-position
;;   extra-css            CSS appended after the generated rules
;;
;; Boolean options are the exception to `#f' meaning "unset": `#:fade-in #f',
;; `#:music #f' and the rest turn a default-on effect off.  `(loka theme)'
;; spells out which options are booleans.
;;
;; The mini widgets are presentation only.  They sit inside the lock surface,
;; cannot authenticate or release the lock, and are off by default.  The music
;; card can call only PlayPause/Next/Previous on a player whose D-Bus name
;; starts with org.mpris.MediaPlayer2.; the weather card makes an HTTPS request
;; to wttr.in for the place it is told about, and nothing else.
;;
;; `#:unavailable-message' was removed with the passwordless lock screen.  A
;; file that still names it loads, and the option is ignored like any other
;; unknown one: there is no screen left that needs a line instead of a
;; password.
;;
;; A missing file is not an error: the program draws the module's defaults.  A
;; file that raises is reported and the defaults are used, so a wrong colour
;; never keeps a session unlocked.
;;
;; A video instead of a picture is one key away:
;;
;;   (loka! #:background-video "~/Videos/rain.webm"
;;          #:background-blur 32
;;          #:background-dim 20)
;;
;; `--set-background PATH' writes exactly that form for you, choosing image or
;; video from the file's extension.  An image command clears a previous video;
;; a video command keeps an existing image as its fallback.

;;; Code:

(define-module (loka config)
  #:use-module (loka theme)
  #:export (loka!
            loka-settings))

;; The one option a settings file is expected to spell differently: `#:message'
;; is the lock screen's message, which `(loka theme)' calls `locked-message'.
;; The theme's spelling stays accepted, so a file written against the module
;; directly still lands.
(define %renamed
  '((message . locked-message)))

(define (option-name option)
  "The symbol OPTION is named by, or #f when it names nothing."
  (cond ((keyword? option) (keyword->symbol option))
        ((symbol? option) option)
        ((string? option) (string->symbol option))
        (else #f)))

(define (settings-option option)
  "OPTION as `(loka theme)' names it."
  (let* ((name (option-name option))
         (renamed (and name (assq-ref %renamed name))))
    (if renamed (symbol->keyword renamed) option)))

(define (canonical-options options)
  "Return the flat OPTIONS list with this page's names rewritten."
  (if (or (null? options) (null? (cdr options)))
      options
      (cons (settings-option (car options))
            (cons (cadr options)
                  (canonical-options (cddr options))))))

(define* (loka! #:rest options)
  "Change the lock screen's settings and answer what they resolved to.

Only the options given are changed: an option that is `#f' keeps its default,
a boolean may be `#f' to turn a default-on effect off, and an option this page
does not know is ignored rather than refused."
  (apply configure-lock! (canonical-options options))
  (loka-settings))

(define (loka-settings)
  "The settings this lock screen will be drawn with, as an alist.

This is the accessor the Rust side reads: the defaults `(loka theme)' starts
with, with every option a settings file named applied over them."
  (lock-theme))
