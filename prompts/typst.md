How to write Typst 0.15. Every example works as it stands.

- Typst is neither LaTeX nor Markdown: there are no backslash commands such as `\frac`, and in formulas parentheses, not braces, group.
- In formulas, letters side by side are read as one name, so put a space between variables (`v y`) and quotes around words (`"if"`).
- Whatever is opened is closed: `$`, `*`, `_`, brackets, quotes. As plain text, `$`, `*`, `_`, `#` and `@` get a backslash; `#` needs it in formulas too (`\#a`).
- In calls such as `mat(...)`, commas separate arguments and semicolons separate rows; quote a comma that is only text.

## Formulas

Spaces just inside both dollar signs put a formula on its own line; without them it stays in the text. Such a formula does not wrap: about 60 characters fit, so break a longer one with ` \`.

```typst
Let $n >= 1$. Then $ (n (n + 1)) / 2 = sum_(i=1)^n i $
```

Fractions, roots, scripts. Double the parentheses of a group to show them.

```typst
$ a / b, quad (a + b) / (c + d), quad ((a + b)) / 2, quad frac(a, b), quad 1 / (1 + 1 / x), quad binom(n, k), quad v = "distance" / t $
$ sqrt(x + 1), quad root(3, x), quad x^2, quad x_i^2, quad x^(2 n), quad a_(i, j), quad x', quad e^(-x^2 / 2) $
$ w = u v x y z, quad |v x y| <= p, quad |v y| >= 1, quad u v^i x y^i z in L $
$ \#a = p + 1, quad \#b = p, quad \#_a (w) = 2 $
$ a^p b^p c^p, quad 0^(n^2), quad w^R, quad Sigma^*, quad (0 | 1)^*, quad overline(L), quad hat(x), quad tilde(x), quad arrow(v), quad dot(x) $
```

Large operators; `limits(...)` puts scripts above and below anything.

```typst
$ sum_(k=0)^oo x^k / k!, quad product_(p "prime") p, quad integral_a^b f(x) dif x, quad integral.cont_C F, quad lim_(x -> 0) (sin x) / x $
$ union.big_(i in I) A_i, quad max_(x in S) f(x), quad limits(=)^"def", quad (dif y) / (dif x), quad (partial f) / (partial x), quad nabla f $
$ underbrace(a + dots.c + a, n "times"), quad a_1, dots, a_n $
```

Sets, logic, relations.

```typst
$ x in A, quad x in.not A, quad A subset B, quad A subset.eq B, quad A subset.eq.not B, quad A union B, quad A inter B $
$ A without B, quad A times B, quad emptyset, quad cal(P)(A) $
$ {x in ZZ | x > 0}, quad {0^(n^2) mid(|) n >= 0}, quad abs(A), quad norm(v), quad floor(x), quad ceil(x), quad chevron.l u, v chevron.r $
$ forall x exists y, quad exists.not x, quad not p, quad p and q, quad p or q, quad top, quad bot, quad Gamma tack.r phi, quad M tack.rr phi $
$ a = b, quad a != b, quad a < b, quad a <= b, quad a >= b, quad a approx b $
$ a equiv b space (mod n), quad a tilde b, quad a prop b, quad a divides b, quad a divides.not b, quad therefore, quad because $
```

Arrows, functions, grammars, reductions. A letter above an arrow is a script of it; `scripts(...)` puts one beside a relation instead of under it.

```typst
$ f: X -> Y, quad x |-> x^2, quad p => q, quad p <=> q, quad a <- b, quad p arrow.r.double.not q, quad a -->^f b $
$ S -> a S b | epsilon, quad S =>^* w, quad delta(q_0, a) = q_1, quad delta: Q times Sigma -> Q, quad q_0 arrow.r.long^a q_1, quad A scripts(<=)_p B $
$ M = (Q, Sigma, delta, q_0, F), quad O(n log n), quad Theta(n^2), quad Omega(n), quad upright(P) subset.eq upright("NP") $
```

Matrices, vectors, cases, aligned steps. `&` marks where lines align, `\` ends a line.

```typst
$ mat(1, 2; 3, 4), quad mat(delim: "[", a, b; c, d), quad mat(delim: "|", a, b; c, d) = a d - b c, quad mat(1, dots.c, 0; dots.v, dots.down, dots.v; 0, dots.c, 1), quad vec(x, y, z) $
$ abs(x) = cases(x & "if" x >= 0, -x & "otherwise") $
$ (a + b)^2 &= (a + b)(a + b) \
            &= a^2 + 2 a b + b^2 && quad "expand" \
            &>= 4 a b $
```

Letters and spacing: Greek letters by name, capitals with a capital; `thin`, `space`, `quad` add space.

```typst
$ alpha, beta, gamma, delta, epsilon, theta, lambda, mu, pi, rho, sigma, phi, psi, omega, quad Gamma, Delta, Theta, Lambda, Sigma, Phi, Psi, Omega $
$ NN, ZZ, QQ, RR, CC, quad cal(A), quad bb(E), quad frak(g), quad bold(x), quad upright(d), quad oo, quad plus.minus, quad dot.op, quad times, quad div, quad compose, quad plus.o, quad degree $
```

## Text

A blank line starts a paragraph, ` \` at the end of a line breaks it. One star is bold, `=` starts a heading; the font has no italic.

```typst
= Title
*Proof.* Suppose not, and let $p$ be the length. \
Then every word is long. A price of \$5, item \#3. #h(1fr) $square$

- a point
  - a point under it
+ first step
+ second step

#text(fill: red)[red], #underline[underlined], `code`
#align(center)[centred]
```

## Tables

`columns` is a number or a list of widths; cells follow row by row, each in brackets.

```typst
#table(columns: 3, [], [$0$], [$1$], [$q_0$], [$q_1$], [$q_0$])

#table(
  columns: (auto, 1fr, auto),
  align: (left, left, center),
  inset: 6pt,
  table.header([*State*], [*Meaning*], [*Next*]),
  [$q_0$], [start], [$q_1$],
  table.cell(colspan: 2)[two columns wide], [$q_2$],
)
```

## Simple diagrams

There are no packages, so place shapes in a box of a fixed size: `dx` and `dy` count from its top left corner, downwards. This draws a state diagram; change the states and arrows.

```typst
#let state(x, y, name, final: false) = place(dx: x - 14pt, dy: y - 14pt, circle(radius: 14pt, inset: 0pt)[
  #set align(center + horizon)
  #if final { place(center + horizon, circle(radius: 11pt)) }
  #name
])
#let head(x, y, angle) = place(dx: x - 6pt, dy: y - 3pt, rotate(angle, origin: right + horizon, polygon(fill: black, (0pt, 0pt), (6pt, 3pt), (0pt, 6pt))))
#let to(x1, x2, y, label) = {
  place(line(start: (x1, y), end: (x2, y)))
  head(x2, y, 0deg)
  place(dx: (x1 + x2) / 2 - 10pt, dy: y - 14pt, box(width: 20pt, align(center, label)))
}
#let loop(x, y, label) = {
  place(curve(curve.move((x - 7pt, y - 12pt)), curve.cubic((x - 16pt, y - 38pt), (x + 16pt, y - 38pt), (x + 7pt, y - 12pt)), stroke: 1pt))
  head(x + 7pt, y - 12pt, 105deg)
  place(dx: x - 10pt, dy: y - 45pt, box(width: 20pt, align(center, label)))
}
#box(width: 240pt, height: 70pt)[
  #to(0pt, 26pt, 50pt, [])
  #state(40pt, 50pt, $q_0$)
  #to(54pt, 106pt, 50pt, $a$)
  #state(120pt, 50pt, $q_1$)
  #loop(120pt, 50pt, $b$)
  #to(134pt, 186pt, 50pt, $a$)
  #state(200pt, 50pt, $q_2$, final: true)
]
```

A tree, or boxes and lines, works the same way; a row of boxes needs no coordinates.

```typst
#let node(x, y, body) = place(dx: x - 12pt, dy: y - 8pt, box(width: 24pt, height: 16pt, fill: white, align(center + horizon, body)))
#box(width: 120pt, height: 70pt)[
  #place(line(start: (60pt, 10pt), end: (30pt, 55pt)))
  #place(line(start: (60pt, 10pt), end: (90pt, 55pt)))
  #node(60pt, 10pt, $S$)
  #node(30pt, 55pt, $a$)
  #node(90pt, 55pt, $B$)
]

#stack(dir: ltr, spacing: 6pt, rect[input], align(horizon, $->$), rect[parse], align(horizon, $->$), rect[output])
```
