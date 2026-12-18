A version 2 line whose length or energy unit has the wrong dimension
is `InvalidUnits` on line 2. So is a unit spelling the specification
does not list, such as `furlong` or an empty string, which was also
accepted before. The same units with another key were already that
class. The two lines now agree, including when `con_spec_minor` is
present. A stock line `{"con_spec_version":2}` is unchanged.
