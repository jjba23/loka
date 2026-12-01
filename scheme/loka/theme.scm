;; loka -- a lock screen and session authenticator written in Rust, GTK4 and
;; GNU Guile Scheme
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

;;; Commentary:
;;
;; The lock screen's theme.  Rust asks this module for `lock-theme', an alist
;; of keys and values, every time a lock screen starts:
;;
;;   background            the colour behind every monitor's surface
;;   background-image      a wallpaper path; `~' is expanded by the lock screen
;;   background-video      a local video or animated GIF; muted and looped
;;   background-blur       how strongly the wallpaper is blurred, in pixels
;;                         (video uses a clipped GSK blur node)
;;   background-dim        a black veil over the wallpaper, in percent
;;   background-fit        cover, contain, fill or scale-down
;;   surface               frosted, solid or ghost; a palette for the panel,
;;                         entry and widget cards
;;   gradient-start        the first colour of a diagonal gradient, or ""
;;   gradient-end          the second colour of that gradient, or ""
;;   panel                 the colour (any CSS colour, alpha included) of the
;;                         centred panel
;;   panel-border          the panel's border colour
;;   panel-border-width    the panel's border width, in pixels
;;   panel-shadow          whether the panel carries a soft drop shadow
;;   panel-halign          start, center or end
;;   panel-valign          start, center or end
;;   panel-margin          space from the edge when the panel is not centred
;;   foreground            the clock, date, prompt and message colour
;;   accent                focus rings and hover states
;;   error-color           "Incorrect password." and the other refusals
;;   font-family           an optional family for every piece of text
;;   clock-format          a strftime(3) format for the clock
;;   date-format           a strftime(3) format for the date
;;   clock-size            clock font size, in pixels
;;   date-size             date font size, in pixels
;;   clock-weight          the clock's font weight, 100 to 900
;;   panel-radius          panel corner radius, in pixels
;;   panel-padding         space inside the panel, in pixels
;;   entry-width           the password entry's minimum width, in pixels
;;   entry-placeholder     a line shown while the password field is empty
;;   entry-radius          the password entry's corner radius, in pixels
;;   entry-background      the password entry's fill
;;   entry-border          the password entry's border colour
;;   show-date             whether the date under the clock is drawn
;;   show-prompt           whether the prompt above the field is drawn
;;   show-unlock-button    whether the Unlock button is drawn
;;   fade-in               whether the lock fades in
;;   fade-ms               how long that fade lasts, in milliseconds
;;   hide-cursor           whether the pointer is hidden while locked
;;   prompt                the line above the password entry
;;   locked-message        the line every other monitor shows
;;   widget-background     the fill of a mini widget's frosted card
;;   widget-border         the border of a mini widget's card
;;   widget-radius         a mini widget's corner radius, in pixels
;;   widget-padding        space inside a mini widget, in pixels
;;   widget-margin         space between a widget and the screen edge
;;   widget-size           the base text size of a mini widget
;;   music                 whether the MPRIS music card is drawn
;;   music-position        top-left, top-center, top-right, bottom-left,
;;                         bottom-center or bottom-right
;;   music-art             whether the current track's album art is drawn
;;   music-controls        whether previous/play-pause/next are drawn
;;   weather               whether the weather card is drawn
;;   weather-position      a corner, as music-position
;;   weather-location      the place the weather service is asked about
;;   weather-units         metric (or celsius) and imperial (or fahrenheit)
;;   weather-refresh       how often the weather is refreshed, in seconds
;;   battery               whether the battery card is drawn
;;   battery-position      a corner, as music-position
;;   extra-css             CSS appended after the generated rules
;;
;; The program's own settings file, $XDG_CONFIG_HOME/loka/settings.scm, imports
;; `(loka config)', which is a named language over this module:
;;
;;   (use-modules (loka config))
;;   (loka! #:background-image "~/Pictures/wall.png"
;;          #:background-blur 40
;;          #:background-dim 25
;;          #:surface 'frosted
;;          #:panel "rgba(20, 24, 31, 0.62)"
;;          #:panel-radius 26
;;          #:accent "#8ab4f8"
;;          #:music #t
;;          #:weather #t
;;          #:weather-location "Oslo"
;;          #:battery #t)
;;
;; `configure-lock!' stays the way a file evaluated *inside* this module
;; changes the look, and the way `(loka config)' applies a settings file.
;;
;; Values that are not set keep the defaults below, an option this module does
;; not know is ignored rather than refused, and a file that raises is reported
;; and ignored rather than half-applied.
;;
;; The boolean options use `%unset' as their default rather than `#f', so a
;; settings file can turn a default-on effect off: `#:fade-in #f' is a real
;; answer, not "unset".  Every other option keeps the older rule that `#f'
;; means "leave it alone".

;;; Code:

(define-module (loka theme)
  ;; The user's file is evaluated into this module with `load'.
  #:declarative? #f
  #:export (configure-lock!
            lock-theme
            reset-lock-theme!))

;; A value no settings file can pass by accident, used to tell "the file did
;; not name this boolean" from "the file named it #f".
(define %unset (list 'unset))

(define (unset? value)
  "True when VALUE means \"this option was not named\"."
  (eq? value %unset))

;; A surface preset is a palette, not a single colour.  It is applied before
;; the rest of the call's keywords, so a colour named in the same call still
;; wins; naming a surface in a later call makes that call's palette the base.
(define %surface-colours
  '((frosted
     (panel . "rgba(24, 27, 34, 0.72)")
     (panel-border . "rgba(255, 255, 255, 0.10)")
     (entry-background . "rgba(10, 12, 16, 0.55)")
     (entry-border . "rgba(255, 255, 255, 0.14)")
     (widget-background . "rgba(20, 24, 31, 0.55)")
     (widget-border . "rgba(255, 255, 255, 0.10)"))
    (solid
     (panel . "#181b22")
     (panel-border . "rgba(255, 255, 255, 0.08)")
     (entry-background . "#101319")
     (entry-border . "rgba(255, 255, 255, 0.10)")
     (widget-background . "#14181f")
     (widget-border . "rgba(255, 255, 255, 0.08)"))
    (ghost
     (panel . "rgba(10, 12, 16, 0.42)")
     (panel-border . "rgba(255, 255, 255, 0.06)")
     (entry-background . "rgba(10, 12, 16, 0.36)")
     (entry-border . "rgba(255, 255, 255, 0.08)")
     (widget-background . "rgba(10, 12, 16, 0.38)")
     (widget-border . "rgba(255, 255, 255, 0.06)"))))

(define (surface-name surface)
  "The canonical name of SURFACE, with the aliases and strings accepted."
  (let ((surface (if (string? surface)
                     (string->symbol (string-downcase surface))
                     surface)))
    (cond ((memq surface '(solid opaque)) 'solid)
          ((memq surface '(ghost clear translucent)) 'ghost)
          (else 'frosted))))

(define (paint-surface! surface)
  "Set the palette SURFACE names, before this call's explicit colours."
  (set-theme! 'surface (surface-name surface))
  (for-each (lambda (pair) (set-theme! (car pair) (cdr pair)))
            (assq-ref %surface-colours (surface-name surface))))

(define %default-theme
  (list
   (cons 'background "#0c0e12")
   (cons 'background-image "")
   (cons 'background-video "")
   (cons 'background-blur 32)
   (cons 'background-dim 20)
   (cons 'background-fit 'cover)
   (cons 'surface 'frosted)
   (cons 'gradient-start "")
   (cons 'gradient-end "")
   (cons 'panel "rgba(24, 27, 34, 0.72)")
   (cons 'panel-border "rgba(255, 255, 255, 0.10)")
   (cons 'panel-border-width 1)
   (cons 'panel-shadow #t)
   (cons 'panel-halign 'center)
   (cons 'panel-valign 'center)
   (cons 'panel-margin 0)
   (cons 'foreground "#eef1f7")
   (cons 'accent "#7aa2f7")
   (cons 'error-color "#ff8f8f")
   (cons 'font-family "")
   (cons 'clock-format "%H:%M")
   (cons 'date-format "%A, %d %B")
   (cons 'clock-size 64)
   (cons 'date-size 18)
   (cons 'clock-weight 300)
   (cons 'panel-radius 18)
   (cons 'panel-padding 32)
   (cons 'entry-width 320)
   (cons 'entry-placeholder "")
   (cons 'entry-radius 12)
   (cons 'entry-background "rgba(10, 12, 16, 0.55)")
   (cons 'entry-border "rgba(255, 255, 255, 0.14)")
   (cons 'show-date #t)
   (cons 'show-prompt #t)
   (cons 'show-unlock-button #t)
   (cons 'fade-in #t)
   (cons 'fade-ms 220)
   (cons 'hide-cursor #t)
   (cons 'prompt "Enter your password")
   (cons 'locked-message "Locked")
   (cons 'widget-background "rgba(20, 24, 31, 0.55)")
   (cons 'widget-border "rgba(255, 255, 255, 0.10)")
   (cons 'widget-radius 18)
   (cons 'widget-padding 14)
   (cons 'widget-margin 28)
   (cons 'widget-size 13)
   (cons 'music #f)
   (cons 'music-position 'top-right)
   (cons 'music-art #t)
   (cons 'music-controls #t)
   (cons 'weather #f)
   (cons 'weather-position 'top-left)
   (cons 'weather-location "")
   (cons 'weather-units 'metric)
   (cons 'weather-refresh 900)
   (cons 'battery #f)
   (cons 'battery-position 'bottom-right)
   (cons 'extra-css "")))

(define (copy-theme theme)
  "Return a shallow copy of THEME, so the defaults stay the defaults."
  (map (lambda (pair) (cons (car pair) (cdr pair))) theme))

(define %theme (copy-theme %default-theme))

(define (set-theme! key value)
  "Set KEY to VALUE in the current theme, adding a key the defaults lack."
  (let ((cell (assq key %theme)))
    (if cell
        (set-cdr! cell value)
        (set! %theme (acons key value %theme)))))

(define* (configure-lock! #:key
                          background
                          background-image
                          background-video
                          background-blur
                          background-dim
                          background-fit
                          surface
                          gradient-start
                          gradient-end
                          panel
                          panel-border
                          panel-border-width
                          (panel-shadow %unset)
                          panel-halign
                          panel-valign
                          panel-margin
                          foreground
                          accent
                          error-color
                          font-family
                          clock-format
                          date-format
                          clock-size
                          date-size
                          clock-weight
                          panel-radius
                          panel-padding
                          entry-width
                          entry-placeholder
                          entry-radius
                          entry-background
                          entry-border
                          (show-date %unset)
                          (show-prompt %unset)
                          (show-unlock-button %unset)
                          (fade-in %unset)
                          fade-ms
                          (hide-cursor %unset)
                          prompt
                          locked-message
                          widget-background
                          widget-border
                          widget-radius
                          widget-padding
                          widget-margin
                          widget-size
                          (music %unset)
                          music-position
                          (music-art %unset)
                          (music-controls %unset)
                          (weather %unset)
                          weather-position
                          weather-location
                          weather-units
                          weather-refresh
                          (battery %unset)
                          battery-position
                          extra-css
                          #:allow-other-keys)
  "Change the lock screen's look.

Only the keys given are changed.  Sizes are pixels and formats are
strftime(3) strings; EXTRA-CSS is appended after the generated stylesheet.
A key this module does not know is ignored, so a newer settings language can
carry an option an older installed module has never heard of.  SURFACE applies
a palette before the other colours in this call, so naming `#:surface 'solid'
and an explicit panel colour works in either order; a later call that names
only SURFACE resets the palette to that preset.

The boolean options accept #f: they default to an internal `unset' value, so
turning a default-on effect off is a real change rather than a request to keep
the default."
  (when surface (paint-surface! surface))
  (when background (set-theme! 'background background))
  (when background-image (set-theme! 'background-image background-image))
  (when background-video (set-theme! 'background-video background-video))
  (when background-blur (set-theme! 'background-blur background-blur))
  (when background-dim (set-theme! 'background-dim background-dim))
  (when background-fit (set-theme! 'background-fit background-fit))
  (when gradient-start (set-theme! 'gradient-start gradient-start))
  (when gradient-end (set-theme! 'gradient-end gradient-end))
  (when panel (set-theme! 'panel panel))
  (when panel-border (set-theme! 'panel-border panel-border))
  (when panel-border-width (set-theme! 'panel-border-width panel-border-width))
  (unless (unset? panel-shadow) (set-theme! 'panel-shadow panel-shadow))
  (when panel-halign (set-theme! 'panel-halign panel-halign))
  (when panel-valign (set-theme! 'panel-valign panel-valign))
  (when panel-margin (set-theme! 'panel-margin panel-margin))
  (when foreground (set-theme! 'foreground foreground))
  (when accent (set-theme! 'accent accent))
  (when error-color (set-theme! 'error-color error-color))
  (when font-family (set-theme! 'font-family font-family))
  (when clock-format (set-theme! 'clock-format clock-format))
  (when date-format (set-theme! 'date-format date-format))
  (when clock-size (set-theme! 'clock-size clock-size))
  (when date-size (set-theme! 'date-size date-size))
  (when clock-weight (set-theme! 'clock-weight clock-weight))
  (when panel-radius (set-theme! 'panel-radius panel-radius))
  (when panel-padding (set-theme! 'panel-padding panel-padding))
  (when entry-width (set-theme! 'entry-width entry-width))
  (when entry-placeholder (set-theme! 'entry-placeholder entry-placeholder))
  (when entry-radius (set-theme! 'entry-radius entry-radius))
  (when entry-background (set-theme! 'entry-background entry-background))
  (when entry-border (set-theme! 'entry-border entry-border))
  (unless (unset? show-date) (set-theme! 'show-date show-date))
  (unless (unset? show-prompt) (set-theme! 'show-prompt show-prompt))
  (unless (unset? show-unlock-button)
    (set-theme! 'show-unlock-button show-unlock-button))
  (unless (unset? fade-in) (set-theme! 'fade-in fade-in))
  (when fade-ms (set-theme! 'fade-ms fade-ms))
  (unless (unset? hide-cursor) (set-theme! 'hide-cursor hide-cursor))
  (when prompt (set-theme! 'prompt prompt))
  (when locked-message (set-theme! 'locked-message locked-message))
  (when widget-background (set-theme! 'widget-background widget-background))
  (when widget-border (set-theme! 'widget-border widget-border))
  (when widget-radius (set-theme! 'widget-radius widget-radius))
  (when widget-padding (set-theme! 'widget-padding widget-padding))
  (when widget-margin (set-theme! 'widget-margin widget-margin))
  (when widget-size (set-theme! 'widget-size widget-size))
  (unless (unset? music) (set-theme! 'music music))
  (when music-position (set-theme! 'music-position music-position))
  (unless (unset? music-art) (set-theme! 'music-art music-art))
  (unless (unset? music-controls) (set-theme! 'music-controls music-controls))
  (unless (unset? weather) (set-theme! 'weather weather))
  (when weather-position (set-theme! 'weather-position weather-position))
  (when weather-location (set-theme! 'weather-location weather-location))
  (when weather-units (set-theme! 'weather-units weather-units))
  (when weather-refresh (set-theme! 'weather-refresh weather-refresh))
  (unless (unset? battery) (set-theme! 'battery battery))
  (when battery-position (set-theme! 'battery-position battery-position))
  (when extra-css (set-theme! 'extra-css extra-css))
  %theme)

(define (lock-theme)
  "Return the current lock theme as an alist of symbols and values."
  %theme)

(define (reset-lock-theme!)
  "Forget every `configure-lock!' call and return the defaults."
  (set! %theme (copy-theme %default-theme))
  #t)
